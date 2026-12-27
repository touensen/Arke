// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tags on files and folders (#312): the app-wide list of what is tagged ([`TagStore`]), kept in
//! step with what happens to the items.
//!
//! - The tags themselves (names, colors, their order) are a setting, so a backup has them; what
//!   is tagged with them is this PC's, and is kept in `%APPDATA%\Arke\tags.jsonl` next to it
//!   ([`arke_core::tags`]), read and written on background threads only (`journal.rs`). What is
//!   changed before it was read waits for that, and quitting waits for what isn't written yet.
//! - A copy of an item's tags is kept with the item itself ([`Shell::keep_tags`]), for when it is
//!   moved by another program or the list is lost.
//! - What Arke moves, renames, copies or deletes takes its tags along: each operation tells what
//!   it did ([`Follower`]), however it was started. What other programs do is found out
//!   (`outside.rs`).

mod journal;
mod outside;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::Fs;
use arke_core::tags::{
    Before, CaughtUp, FileId, Line, Mark, Tag, TagColor, TagId, TagItems, clean_name, lines_text,
    named, next_color, same_name,
};
use gpui::{App, AppContext, Context, Entity, Global, Subscription};
use parking_lot::Mutex;

use self::journal::{Journal, Loaded};
use self::outside::Sought;
use crate::settings::SettingsStore;
use crate::shell::{FileOp, OpOutcome, SettledOp, Shell, ShellError, Undo};

#[cfg(test)]
pub(crate) use outside::{Look, look};

/// What an operation did to items that may be tagged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Went {
    /// Each was at the first path and is at the second, all at once.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// Each at the first path has a copy at the second.
    Copied(Vec<(PathBuf, PathBuf)>),
    /// Deleted, and maybe coming back.
    Deleted(Vec<PathBuf>),
    /// Back where they were.
    Back(Vec<PathBuf>),
    /// Deleted for good.
    Gone(Vec<PathBuf>),
}

/// Tells the store what happened to items, from any thread. Without a store (a benchmark) nobody
/// listens.
#[derive(Clone)]
pub(crate) struct Follower(Option<flume::Sender<Went>>);

impl Follower {
    pub(crate) fn of(cx: &App) -> Self {
        Self(TagStore::try_global(cx).map(|store| store.read(cx).follower.clone()))
    }

    fn tell(&self, went: Went) {
        if let Some(store) = &self.0 {
            let _ = store.send(went);
        }
    }

    /// The operation `op` ended in `result`, undone by `undo`; `copies` says which copy is of
    /// which source.
    pub(crate) fn done(
        &self,
        op: &SettledOp,
        result: &Result<OpOutcome, ShellError>,
        undo: Option<&Undo>,
        copies: impl FnOnce(&[PathBuf]) -> Vec<(PathBuf, Option<PathBuf>)>,
    ) {
        if self.0.is_some()
            && let Some(went) = went(op, result, undo, copies)
        {
            self.tell(went);
        }
    }

    /// `undo` was carried out.
    pub(crate) fn undone(&self, undo: &Undo, result: &Result<OpOutcome, ShellError>) {
        let failed = failed_in(result);
        match undo {
            Undo::PutBack(items) => {
                let back: Vec<(PathBuf, PathBuf)> = items
                    .iter()
                    .map(|item| (PathBuf::from(&item.now), item.parent.join(&item.name)))
                    .filter(|(now, home)| !failed.contains(now) && !failed.contains(home))
                    .collect();
                if done(result) {
                    // From the Recycle Bin, or from where they were moved to: for each the other
                    // finds nothing to do.
                    let homes = back.iter().map(|(_, home)| home.clone()).collect();
                    self.tell(Went::Moved(back));
                    self.tell(Went::Back(homes));
                }
            }
            Undo::Remove(paths) => {
                if done(result) {
                    self.tell(Went::Deleted(without(paths, &failed)));
                }
            }
        }
    }
}

/// Whether an operation went on to its end, items it failed on aside.
const fn done(result: &Result<OpOutcome, ShellError>) -> bool {
    matches!(result, Ok(OpOutcome::Done) | Err(ShellError::Items { .. }))
}

fn failed_in(result: &Result<OpOutcome, ShellError>) -> HashSet<PathBuf> {
    match result {
        Err(ShellError::Items { failed }) => failed.iter().map(|f| f.path.clone()).collect(),
        _ => HashSet::new(),
    }
}

fn without(paths: &[PathBuf], failed: &HashSet<PathBuf>) -> Vec<PathBuf> {
    let kept = paths.iter().filter(|path| !failed.contains(*path));
    kept.cloned().collect()
}

/// What `op` did, by how it is undone, which lists what was done even when it was cancelled; by
/// what it was asked where there is no undo (a drive without a Recycle Bin, as administrator)
/// and it ran to its end.
fn went(
    op: &SettledOp,
    result: &Result<OpOutcome, ShellError>,
    undo: Option<&Undo>,
    copies: impl FnOnce(&[PathBuf]) -> Vec<(PathBuf, Option<PathBuf>)>,
) -> Option<Went> {
    let went = match (&op.op, undo) {
        (FileOp::Delete { .. }, Some(Undo::PutBack(items))) => Went::Deleted(
            items
                .iter()
                .map(|item| item.parent.join(&item.name))
                .collect(),
        ),
        (FileOp::Delete { paths, recycle }, _) if done(result) => {
            let paths = without(paths, &failed_in(result));
            if *recycle {
                Went::Deleted(paths)
            } else {
                Went::Gone(paths)
            }
        }
        (
            FileOp::Move { .. } | FileOp::Rename { .. } | FileOp::RenameMany { .. },
            Some(Undo::PutBack(items)),
        ) => Went::Moved(
            items
                .iter()
                .map(|item| (item.parent.join(&item.name), PathBuf::from(&item.now)))
                .collect(),
        ),
        (FileOp::Copy { .. }, undo) => {
            let made = match undo {
                Some(Undo::Remove(made)) => made.as_slice(),
                _ if done(result) => &[],
                _ => return None,
            };
            let failed = failed_in(result);
            Went::Copied(
                copies(made)
                    .into_iter()
                    .filter_map(|(from, to)| Some((from, to?)))
                    .filter(|(from, to)| !failed.contains(from) && !failed.contains(to))
                    .collect(),
            )
        }
        (FileOp::Move { .. }, _) if done(result) => {
            let failed = failed_in(result);
            Went::Moved(
                op.items
                    .iter()
                    .filter(|item| !failed.contains(&item.source))
                    .filter_map(|item| Some((item.source.clone(), item.target()?)))
                    .collect(),
            )
        }
        (FileOp::Rename { path, new_name }, _) if done(result) => {
            Went::Moved(renamed([(path, new_name)], &failed_in(result)))
        }
        (FileOp::RenameMany { items }, _) if done(result) => Went::Moved(renamed(
            items.iter().map(|(path, name)| (path, name)),
            &failed_in(result),
        )),
        _ => return None,
    };
    Some(went)
}

fn renamed<'a>(
    items: impl IntoIterator<Item = (&'a PathBuf, &'a String)>,
    failed: &HashSet<PathBuf>,
) -> Vec<(PathBuf, PathBuf)> {
    items
        .into_iter()
        .filter(|(path, _)| !failed.contains(*path))
        .map(|(path, name)| (path.clone(), path.with_file_name(name)))
        .collect()
}

/// A tag being put on one item after another (#312): the pointer carries it until Esc.
pub(crate) struct Sticking {
    pub(crate) tag: TagId,
    /// What the items had, for one undo of all of it.
    before: Before,
}

/// What the thread that keeps the copies with the items is told.
enum Keep {
    /// The copies of these are to be brought up to date.
    Items {
        items: Vec<Kept>,
        /// The names that are this user's tags, those just renamed or deleted included.
        ours: Vec<String>,
    },
    /// Say so once what was asked before is done.
    Flush(flume::Sender<()>),
}

/// An item whose copy of its tags is to be brought up to date.
struct Kept {
    path: PathBuf,
    /// Its number, when only the item the list means will do: another drive under the same letter
    /// may have one of that name, which isn't this one's to change.
    file: Option<FileId>,
    now: Vec<Mark>,
}

/// Does what is asked of the thread that keeps the copies, and tells the items' `numbers`, those
/// asked for together at once.
fn keep_copies(
    shell: &dyn Shell,
    asked: &flume::Receiver<Keep>,
    numbers: &flume::Sender<Vec<(PathBuf, FileId)>>,
) {
    while let Ok(keep) = asked.recv() {
        let (items, ours) = match keep {
            Keep::Items { items, ours } => (items, ours),
            Keep::Flush(done) => {
                let _ = done.send(());
                continue;
            }
        };
        let ours = |name: &str| ours.iter().any(|own| same_name(own, name));
        let mut numbered = Vec::new();
        for Kept { path, file, now } in items {
            let is = if file.is_some() || !now.is_empty() {
                shell.file_id(&path)
            } else {
                None
            };
            let there = |was: FileId| is.is_some_and(|is| is.volume == was.volume);
            if !file.is_none_or(there) {
                continue;
            }
            shell.keep_tags(&path, &now, &ours);
            if let Some(is) = is
                && !now.is_empty()
            {
                numbered.push((path, is));
            }
        }
        if !numbered.is_empty() {
            let _ = numbers.send(numbered);
        }
    }
}

/// What a deleted tag needs to come back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Removed {
    tag: Tag,
    /// Its place in the list.
    at: usize,
    before: Before,
    /// The items that had it.
    items: Vec<Sought>,
}

/// What undoes a change of tags.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TagUndo {
    /// The items have what they had.
    Items(Before),
    /// The tag comes back, on what had it.
    Restore(Box<Removed>),
    /// It goes again.
    Remove(TagId),
}

impl TagUndo {
    /// How many items it changes.
    pub(crate) const fn count(&self) -> usize {
        match self {
            Self::Items(before) => before.len(),
            Self::Restore(removed) => removed.before.len(),
            Self::Remove(_) => 0,
        }
    }

    /// "“Work”: 3 items", of the tag that was put on them; or taken off them all.
    pub(crate) fn told(&self, tag: TagId, name: &str) -> String {
        let put = match self {
            Self::Items(before) => before.without(tag),
            Self::Restore(_) | Self::Remove(_) => self.count(),
        };
        if put > 0 {
            tn!("tag.stuck", put, tag = name).into_owned()
        } else {
            tn!("tag.unstuck", self.count(), tag = name).into_owned()
        }
    }
}

type Waiting = Box<dyn FnOnce(&mut TagStore, &mut Context<TagStore>)>;

/// What is tagged, app-wide. Views draw from it; it saves itself.
pub(crate) struct TagStore {
    items: TagItems,
    /// Until the file was read, what is asked waits.
    loaded: bool,
    waiting: Vec<Waiting>,
    /// The file couldn't be read, or isn't there though there are tags: what is kept with the
    /// items themselves is looked at in the folders shown, each once. These were looked at.
    looking: Option<HashSet<String>>,
    /// Up to when the files of each folder were asked for tags from elsewhere; the thread of
    /// `outside.rs` goes on from there.
    caught_up: Arc<Mutex<CaughtUp>>,
    path: Option<PathBuf>,
    disk: Option<Disk>,
    outside: outside::Outside,
    journal: Option<Journal>,
    keeper: Option<flume::Sender<Keep>>,
    follower: flume::Sender<Went>,
    /// What wasn't followed yet, for when Arke quits.
    went: flume::Receiver<Went>,
    numbers: flume::Sender<Vec<(PathBuf, FileId)>>,
    /// As [`Self::went`], of the items' numbers.
    numbered: flume::Receiver<Vec<(PathBuf, FileId)>>,
    sticking: Option<Sticking>,
    /// Waits for the settings to be read.
    settings: Option<Subscription>,
    /// Writes what isn't written yet when Arke quits.
    _quit: Option<Subscription>,
}

/// Where the items are.
pub(crate) type Disk = (Arc<dyn Fs>, Arc<dyn Shell>);

struct GlobalTags(Entity<TagStore>);

impl Global for GlobalTags {}

/// `%APPDATA%\Arke\tags.jsonl`, next to the settings (string work only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("tags.jsonl")
}

impl TagStore {
    /// Creates the app-wide store and reads the file in the background. `path` is `None` to keep
    /// it in memory only, `disk` to leave the items themselves alone (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, disk: Option<Disk>, cx: &mut App) -> Entity<Self> {
        let (follower, went) = flume::unbounded::<Went>();
        let (numbers, numbered) = flume::unbounded::<Vec<(PathBuf, FileId)>>();
        let store = cx.new(|cx| Self {
            items: TagItems::default(),
            loaded: path.is_none(),
            waiting: Vec::new(),
            looking: None,
            caught_up: Arc::default(),
            path: path.clone(),
            disk,
            outside: outside::Outside::default(),
            journal: None,
            keeper: None,
            follower,
            went: went.clone(),
            numbers,
            numbered: numbered.clone(),
            sticking: None,
            settings: None,
            _quit: path
                .is_some()
                .then(|| cx.on_app_quit(Self::save_before_quit)),
        });
        cx.set_global(GlobalTags(store.clone()));
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(went) = went.recv_async().await {
                let told = weak.update(cx, |store, cx| {
                    store.when_loaded(cx, move |store, cx| store.follow(went, cx));
                });
                if told.is_err() {
                    return;
                }
            }
        })
        .detach();
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(numbers) = numbered.recv_async().await {
                let told = weak.update(cx, |store, _| store.number(numbers));
                if told.is_err() {
                    return;
                }
            }
        })
        .detach();
        let Some(path) = path else {
            return store;
        };
        let (tx, rx) = flume::bounded::<Loaded>(1);
        crate::explorer::spawn_thread("tags-load", move || {
            if let Some(loaded) = journal::load(&path, || tx.is_disconnected()) {
                let _ = tx.send(loaded);
            }
        });
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            if let Ok(loaded) = rx.recv_async().await {
                let _ = weak.update(cx, |store, cx| store.settings_first(loaded, cx));
            }
        })
        .detach();
        store
    }

    /// The app-wide store; made in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalTags>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, None, cx),
        }
    }

    /// The app-wide store if it was set up, for what can't make it (drawing, building a menu).
    pub(crate) fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalTags>().map(|g| g.0.clone())
    }

    /// [`Self::loaded`] once the settings were read too: they say which tags there are.
    fn settings_first(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        let settings = SettingsStore::global(cx);
        if settings.read(cx).is_loaded() {
            self.loaded(loaded, cx);
            return;
        }
        let mut loaded = Some(loaded);
        self.settings = Some(cx.observe(&settings, move |store, settings, cx| {
            if settings.read(cx).is_loaded()
                && let Some(loaded) = loaded.take()
            {
                store.loaded(loaded, cx);
            }
        }));
    }

    fn loaded(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        let Loaded { read, lost } = loaded;
        // The settings lost the tags the list still knows: they come back with it.
        let known = tags(cx);
        let missing: Vec<Tag> = read
            .tags
            .iter()
            .filter(|tag| {
                !known.iter().any(|k| k.id == tag.id) && read.items.totals().contains_key(&tag.id)
            })
            .cloned()
            .collect();
        if !missing.is_empty() {
            log::warn!(
                "{} tags come back from the list of what has them",
                missing.len()
            );
            change_tags(cx, |tags| tags.extend(missing));
        }
        // Written without what can't be read of it, it isn't found damaged again on the next start.
        let afresh = read.mostly_old() || read.torn || read.unread > 0;
        self.items = read.items;
        // With some of it lost, the folders are read for tags again: those not opened today, too.
        *self.caught_up.lock() = if lost {
            CaughtUp::default()
        } else {
            read.caught_up
        };
        if !tags(cx).is_empty() {
            if lost {
                self.looking = Some(HashSet::new());
            }
            // With the list lost, what it knew may be in any file, however old.
            self.begin(if lost {
                SystemTime::UNIX_EPOCH
            } else {
                SystemTime::now()
            });
        }
        if afresh {
            let mut list = self.items.write(&tags(cx), &self.caught_up.lock());
            for line in read.unknown {
                list.push_str(&line);
                list.push('\n');
            }
            self.write(|journal| journal.afresh(list));
        }
        self.loaded = true;
        for asked in std::mem::take(&mut self.waiting) {
            asked(self, cx);
        }
        cx.notify();
    }

    /// Tags are kept from `from` on, unless they already were: in a folder not opened since then,
    /// what changed before isn't asked for tags from elsewhere ([`CaughtUp::begun`]).
    fn begin(&mut self, from: SystemTime) {
        let mut caught_up = self.caught_up.lock();
        if caught_up.begun.is_some() {
            return;
        }
        caught_up.begun = Some(from);
        drop(caught_up);
        self.append(lines_text([Line::Begun { begun: from }]));
    }

    /// Runs `then` now, or once the file was read.
    pub(crate) fn when_loaded(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.loaded {
            then(self, cx);
        } else {
            self.waiting.push(Box::new(then));
        }
    }

    /// What has which tags.
    pub(crate) const fn items(&self) -> &TagItems {
        &self.items
    }

    /// The tag the pointer carries.
    pub(crate) const fn sticking(&self) -> Option<&Sticking> {
        self.sticking.as_ref()
    }

    /// Asks the file's thread for something, if there is a file.
    fn write(&mut self, ask: impl FnOnce(&Journal) -> bool) {
        let Some(path) = &self.path else {
            return;
        };
        let journal = self
            .journal
            .get_or_insert_with(|| Journal::open(path.clone()));
        if !ask(journal) {
            self.journal = None;
        }
    }

    fn append(&mut self, lines: String) {
        self.write(|journal| journal.append(lines));
    }

    fn write_lines(&mut self) {
        let lines = self.items.take_lines();
        if !lines.is_empty() {
            self.append(lines_text(lines));
        }
    }

    /// Notes the numbers of items.
    fn number(&mut self, numbers: Vec<(PathBuf, FileId)>) {
        for (path, file) in numbers {
            self.items.numbered(&path, file);
        }
        self.write_lines();
    }

    /// Quitting: what isn't followed or written yet is, before the process ends. The list goes
    /// first; the copies kept with the items may take longer than there is time for.
    fn save_before_quit(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let mut last = Vec::new();
        if self.loaded {
            let went: Vec<Went> = self.went.try_iter().collect();
            for went in went {
                self.follow(went, cx);
            }
            let numbers: Vec<_> = self.numbered.try_iter().flatten().collect();
            self.number(numbers);
            last.extend(self.journal.as_ref().map(Journal::flush));
            if let Some(keeper) = &self.keeper {
                let (done, hears) = flume::bounded(1);
                let _ = keeper.send(Keep::Flush(done));
                last.push(hears);
            }
        } else if !self.waiting.is_empty() {
            log::warn!(
                "{} changes of tags are lost: the list of them was never read",
                self.waiting.len()
            );
        }
        async move {
            for done in last {
                let _ = done.recv_async().await;
            }
        }
    }

    /// Something changed: it is written and drawn.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.write_lines();
        cx.notify();
    }

    /// Brings the copies kept with `paths` up to date with what they have.
    fn keep(&mut self, paths: impl IntoIterator<Item = PathBuf>, cx: &App) {
        self.keep_with(paths.into_iter().map(|path| (path, None)), None, cx);
    }

    /// [`Self::keep`] of `items`, all that have a tag that was changed; those with a number only
    /// while their drive is there. `also`: a name that was this user's until now.
    fn keep_with(
        &mut self,
        items: impl IntoIterator<Item = Sought>,
        also: Option<String>,
        cx: &App,
    ) {
        let Some((_, shell)) = self.disk.clone() else {
            return;
        };
        let tags = tags(cx);
        let items: Vec<Kept> = items
            .into_iter()
            .map(|(path, file)| {
                let has = self.items.of(&arke_core::path::key(&path));
                let now = marks_of(has, &tags);
                Kept { path, file, now }
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let ours = tags.into_iter().map(|tag| tag.name).chain(also).collect();
        let numbers = self.numbers.clone();
        let keeper = self.keeper.get_or_insert_with(|| {
            let (asks, asked) = flume::unbounded::<Keep>();
            crate::explorer::spawn_thread("tags-keep", move || {
                keep_copies(shell.as_ref(), &asked, &numbers);
            });
            asks
        });
        let _ = keeper.send(Keep::Items { items, ours });
    }

    /// The items that have the tag `id`, and are there as far as is known.
    fn with_tag(&self, id: TagId) -> Vec<Sought> {
        self.items
            .iter()
            .filter(|(_, item)| !item.gone && item.has_any(&[id]))
            .map(|(_, item)| (item.path.clone(), item.file))
            .collect()
    }

    /// Puts `tag` on `paths`, or takes it off them. What undoes it is returned, when anything
    /// changed. Only what is on the disk can have tags: the rest is left out. Before the file was
    /// read nobody knows what they have: it is done after that, and nothing returned.
    pub(crate) fn set(
        &mut self,
        paths: &[PathBuf],
        tag: TagId,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Option<TagUndo> {
        if !self.loaded {
            let paths = paths.to_vec();
            self.when_loaded(cx, move |store, cx| {
                store.set(&paths, tag, on, cx);
            });
            return None;
        }
        let paths = paths.iter().map(PathBuf::as_path).filter(|p| can_tag(p));
        let before = self.items.set(paths, tag, on);
        if before.is_empty() {
            return None;
        }
        self.keep(before.paths().map(Path::to_path_buf), cx);
        self.changed(cx);
        Some(TagUndo::Items(before))
    }

    /// Carries out `undo`; what undoes that in turn is returned. Before the file was read, as
    /// [`Self::set`].
    pub(crate) fn undo(&mut self, undo: TagUndo, cx: &mut Context<Self>) -> Option<TagUndo> {
        if !self.loaded {
            self.when_loaded(cx, move |store, cx| {
                store.undo(undo, cx);
            });
            return None;
        }
        match undo {
            TagUndo::Items(before) => {
                let now = self.items.undo(&before);
                self.keep(before.paths().map(Path::to_path_buf), cx);
                self.changed(cx);
                Some(TagUndo::Items(now))
            }
            TagUndo::Restore(removed) => {
                let Removed {
                    tag,
                    at,
                    before,
                    items,
                } = *removed;
                let id = tag.id;
                change_tags(cx, |tags| {
                    if !tags.iter().any(|t| t.id == tag.id) {
                        tags.insert(at.min(tags.len()), tag);
                    }
                });
                self.items.undo(&before);
                for (path, file) in &items {
                    if let Some(file) = file {
                        self.items.numbered(path, *file);
                    }
                }
                self.keep_with(items, None, cx);
                self.changed(cx);
                Some(TagUndo::Remove(id))
            }
            TagUndo::Remove(id) => self.remove_tag(id, cx),
        }
    }

    /// Makes a tag called `name`, or finds the one there is. `None` when nothing is left of the
    /// name once tidied.
    pub(crate) fn make_tag(
        &mut self,
        name: &str,
        color: Option<TagColor>,
        cx: &mut Context<Self>,
    ) -> Option<TagId> {
        let name = clean_name(name);
        if name.is_empty() {
            return None;
        }
        let known = tags(cx);
        if let Some(tag) = named(&known, &name) {
            return Some(tag.id);
        }
        // Past every number still in use: an item's tag never becomes another one.
        let highest = known.iter().map(|tag| tag.id.0);
        let used = self.items.totals();
        let id = highest
            .chain(used.keys().map(|id| id.0))
            .max()
            .map_or(1, |id| id + 1);
        let tag = Tag {
            id: TagId(id),
            name,
            color: color.unwrap_or_else(|| next_color(&known)),
        };
        // Before the file was read nobody knows whether this is the first.
        if self.loaded {
            self.begin(SystemTime::now());
        }
        self.note_tag(&tag, cx);
        change_tags(cx, |tags| tags.push(tag));
        cx.notify();
        Some(TagId(id))
    }

    /// The list notes what `tag` is, too.
    fn note_tag(&mut self, tag: &Tag, cx: &mut Context<Self>) {
        let line = lines_text([Line::Tag { tag: tag.clone() }]);
        self.when_loaded(cx, |store, _| store.append(line));
    }

    /// Gives `tag` another name or color. `false` when another tag has the name, or nothing is
    /// left of it.
    pub(crate) fn change_tag(
        &mut self,
        id: TagId,
        name: &str,
        color: TagColor,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = clean_name(name);
        let known = tags(cx);
        let taken = known
            .iter()
            .any(|t| t.id != id && same_name(&t.name, &name));
        let Some(old) = known.iter().find(|t| t.id == id) else {
            return false;
        };
        if name.is_empty() || taken {
            return false;
        }
        let new = Tag { id, name, color };
        if new == *old {
            return true;
        }
        let old = old.name.clone();
        self.note_tag(&new, cx);
        change_tags(cx, |tags| {
            if let Some(tag) = tags.iter_mut().find(|t| t.id == id) {
                *tag = new;
            }
        });
        self.when_loaded(cx, move |store, cx| {
            let tagged = store.with_tag(id);
            store.keep_with(tagged, Some(old), cx);
        });
        cx.notify();
        true
    }

    /// Puts tag `id` at place `to` of the list.
    pub(crate) fn move_tag(id: TagId, to: usize, cx: &mut Context<Self>) {
        change_tags(cx, |tags| {
            if let Some(at) = tags.iter().position(|tag| tag.id == id) {
                let tag = tags.remove(at);
                tags.insert(to.min(tags.len()), tag);
            }
        });
        cx.notify();
    }

    /// Deletes a tag, off everything that has it. What brings it back is returned. Before the file
    /// was read, as [`Self::set`].
    pub(crate) fn remove_tag(&mut self, id: TagId, cx: &mut Context<Self>) -> Option<TagUndo> {
        if !self.loaded {
            self.when_loaded(cx, move |store, cx| {
                store.remove_tag(id, cx);
            });
            return None;
        }
        let known = tags(cx);
        let at = known.iter().position(|tag| tag.id == id)?;
        let tag = known[at].clone();
        change_tags(cx, |tags| tags.retain(|t| t.id != id));
        let items = self.with_tag(id);
        let before = self.items.drop_tag(id);
        self.keep_with(items.iter().cloned(), Some(tag.name.clone()), cx);
        if self.sticking.as_ref().is_some_and(|s| s.tag == id) {
            self.sticking = None;
        }
        self.changed(cx);
        Some(TagUndo::Restore(Box::new(Removed {
            tag,
            at,
            before,
            items,
        })))
    }

    /// The pointer carries `tag` from now on.
    pub(crate) fn start_sticking(&mut self, tag: TagId, cx: &mut Context<Self>) {
        self.sticking = Some(Sticking {
            tag,
            before: Before::default(),
        });
        cx.notify();
    }

    /// Puts the tag carried on `paths`, or takes it off when they all have it.
    pub(crate) fn stick(&mut self, paths: &[PathBuf], on: bool, cx: &mut Context<Self>) {
        let Some(tag) = self.sticking.as_ref().map(|s| s.tag) else {
            return;
        };
        let paths = paths.to_vec();
        self.when_loaded(cx, move |store, cx| {
            if let Some(TagUndo::Items(before)) = store.set(&paths, tag, on, cx)
                && let Some(sticking) = store.sticking.as_mut().filter(|s| s.tag == tag)
            {
                sticking.before.and(before);
            }
        });
    }

    /// The pointer lets go of the tag. What undoes all of it is returned, when anything was
    /// changed.
    pub(crate) fn stop_sticking(&mut self, cx: &mut Context<Self>) -> Option<(TagId, TagUndo)> {
        let mut done = self.sticking.take()?;
        done.before.settle(&self.items);
        cx.notify();
        (!done.before.is_empty()).then_some((done.tag, TagUndo::Items(done.before)))
    }

    fn follow(&mut self, went: Went, cx: &mut Context<Self>) {
        let revision = self.items.revision();
        let again = match went {
            Went::Moved(pairs) => self.items.moved(&pairs),
            Went::Copied(pairs) => pairs
                .iter()
                .flat_map(|(from, to)| self.items.copied(from, to))
                .collect(),
            Went::Deleted(paths) => {
                for path in &paths {
                    self.items.set_gone(path, true);
                }
                Vec::new()
            }
            Went::Back(paths) => {
                for path in &paths {
                    self.items.set_gone(path, false);
                }
                Vec::new()
            }
            Went::Gone(paths) => {
                for path in &paths {
                    self.items.forget(path);
                }
                Vec::new()
            }
        };
        if self.items.revision() != revision {
            self.keep(again, cx);
            self.changed(cx);
        }
    }
}

/// Whether the item at `path` can be tagged: on the disk (not in an archive, on a server or a
/// phone), and no drive.
pub(crate) fn can_tag(path: &Path) -> bool {
    !arke_core::site::off_disk(path) && path.parent().is_some()
}

/// Takes in the tags the item at `path` says it has, if nothing is known of it.
pub(crate) fn ask_of(path: &Path, cx: &mut App) {
    if on(cx)
        && let Some(store) = TagStore::try_global(cx)
    {
        store.update(cx, |store, cx| store.appeared(vec![path.to_path_buf()], cx));
    }
}

/// The tags, in the user's order.
pub(crate) fn tags(cx: &App) -> Vec<Tag> {
    SettingsStore::try_global(cx).map_or_default(|s| s.read(cx).settings.tags.clone())
}

/// The tags `text`, typed to find one, leaves, and the name of the one it would make, when none
/// is called that.
pub(crate) fn find(text: &str, cx: &App) -> (Vec<Tag>, Option<String>) {
    let mut tags = tags(cx);
    let name = clean_name(text);
    if name.is_empty() {
        return (tags, None);
    }
    let make = named(&tags, &name).is_none().then_some(name);
    let typed = text.trim().to_lowercase();
    tags.retain(|tag| tag.name.to_lowercase().contains(&typed));
    (tags, make)
}

/// Whether tags are shown and offered at all.
pub(crate) fn on(cx: &App) -> bool {
    SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.tags_on)
}

fn change_tags(cx: &mut App, change: impl FnOnce(&mut Vec<Tag>)) {
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|settings| change(&mut settings.tags), cx);
    });
}

/// What `ids` are, as the copy kept with an item says it.
fn marks_of(ids: &[TagId], tags: &[Tag]) -> Vec<Mark> {
    ids.iter()
        .filter_map(|id| tags.iter().find(|tag| tag.id == *id))
        .map(|tag| Mark {
            name: tag.name.clone(),
            color: Some(tag.color),
        })
        .collect()
}
