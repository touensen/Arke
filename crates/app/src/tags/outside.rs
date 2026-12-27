// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs do to tagged items (#312): the list of tags follows.
//!
//! - Items of a folder shown that went away, or came back, are looked for by the number the file
//!   system knows them by: moved on the same drive they keep their tags, wherever they are now.
//! - The rest of a drive's tagged items are looked at when a folder of it is shown and when the
//!   window comes to the front, so what is below other folders is counted right. Only drives of
//!   this PC, and only as often as it takes no time to speak of ([`WORTH`]).
//! - An item that says it has tags the list knows nothing of (copied here by another program, on
//!   a stick from another PC) gets them back: as it appears in the folder shown, and as it is
//!   previewed.
//! - What came while nobody looked is asked as its folder is shown ([`Filling`]): the items that
//!   changed since the folder's were last asked, told by the listing, so nothing else is opened.
//!   Not on servers and in sync folders, where that takes long or could download files. With the
//!   list lost, every item of the folders shown is asked, once.
//!
//! One thread asks the disk, in the order it is told, and fills folders in between; the UI never
//! waits for it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use arke_core::tags::{CaughtUp, FileId, Item, Line, Mark, lines_text, row_key};
use arke_core::{Entry, Fs};
use gpui::Context;
use parking_lot::Mutex;

use super::{TagStore, can_tag, tags};
use crate::shell::{Shell, Whereabouts};

/// How many times as long as looking at a drive's items took passes before they are looked at
/// again: a hundredth of the time at most goes into it.
const WORTH: u32 = 100;

/// An item to look for: where the list has it, and its number.
pub(super) type Sought = (PathBuf, Option<FileId>);

/// A drive's items, looked at.
pub(super) enum Looked {
    /// They are being looked at.
    Now,
    /// They were, and it took this long.
    Done { at: Instant, took: Duration },
}

/// What the thread is asked.
enum Ask {
    /// Which of the folder's tagged items the `entries` listed don't agree with, and what became
    /// of those.
    Folder {
        folder: String,
        entries: Arc<Vec<Entry>>,
        tagged: Vec<Item>,
    },
    /// What became of the items of a drive.
    Drive { drive: String, tagged: Vec<Sought> },
    /// The tags kept with these items. `make`: see [`TagStore::adopt`].
    Kept { paths: Vec<PathBuf>, make: bool },
    /// The tags kept with what came to a folder while nobody looked.
    Fill(Fill),
}

/// A folder to fill in.
struct Fill {
    folder: PathBuf,
    entries: Arc<Vec<Entry>>,
    /// The folder's key when the list was lost: all its items are asked, not only those changed.
    every: Option<String>,
    network: bool,
    /// Held by the pane for as long as it shows this listing.
    shown: Weak<()>,
}

/// A folder being filled in: its items are asked one at a time, so that what else the thread is
/// asked goes first, and leaving the folder stops it.
struct Filling {
    folder: PathBuf,
    every: Option<String>,
    make: bool,
    shown: Weak<()>,
    /// The items to ask and when each last changed, the latest first: they are taken from the
    /// end, so where it stops everything before a time was asked.
    left: Vec<(Option<SystemTime>, Arc<str>)>,
    /// What was found and not told yet.
    found: Vec<(PathBuf, Vec<Mark>)>,
    /// The folder's own number; none of a folder on a server.
    number: Option<FileId>,
    /// When it started, by the clock files get their times from.
    now: SystemTime,
    /// All that changed up to then was asked.
    to: Option<SystemTime>,
}

impl Filling {
    /// `None` when there is nothing to ask: the usual, as only what changed is asked.
    fn start(fill: Fill, shell: &dyn Shell, caught_up: &Mutex<CaughtUp>) -> Option<Self> {
        let Fill {
            folder,
            entries,
            every,
            network,
            shown,
        } = fill;
        if shown.strong_count() == 0 {
            return None;
        }
        let number = if network {
            None
        } else {
            shell.file_id(&folder)
        };
        // Drives whose files have no numbers (FAT, exFAT) keep nothing with their files either.
        if number.is_none() && every.is_none() {
            return None;
        }
        let now = SystemTime::now();
        let since = number.map(|number| caught_up.lock().since(number, now));
        let mut left: Vec<(Option<SystemTime>, Arc<str>)> = entries
            .iter()
            .filter(|entry| !entry.is_cloud_placeholder())
            .map(|entry| (entry.last_changed(), entry))
            // A link's tags are those of what it points at, which may be on a server.
            .filter(|(changed, entry)| every.is_some() || (!entry.is_link() && *changed > since))
            .map(|(changed, entry)| (changed, Arc::clone(&entry.name)))
            .collect();
        // The pane changes its list in place only while nobody else holds it.
        drop(entries);
        if left.is_empty() || (!network && shell.cloud_scan(&folder, &[]).sync_root) {
            return None;
        }
        left.sort_unstable_by_key(|(changed, _)| Reverse(*changed));
        Some(Self {
            folder,
            every,
            // As in [`TagStore::appeared`].
            make: !network,
            shown,
            left,
            found: Vec::new(),
            number,
            now,
            to: None,
        })
    }

    /// Asks the next item, unless the folder isn't shown any more. Returns whether to go on.
    fn ask_next(&mut self, shell: &dyn Shell) -> bool {
        if self.shown.strong_count() == 0 {
            return false;
        }
        let Some((changed, name)) = self.left.pop() else {
            return false;
        };
        let path = self.folder.join(&*name);
        let marks = shell.kept_tags(&path);
        if !marks.is_empty() {
            self.found.push((path, marks));
        }
        // Others that changed at the same moment are still to be asked. A time to come says
        // nothing of what changes until then.
        let last_of_then = self.left.last().is_none_or(|(next, _)| *next != changed);
        if last_of_then && changed <= Some(self.now) {
            self.to = changed;
        }
        !self.left.is_empty()
    }

    /// It is over: what it found last, and how far it came.
    fn end(self, caught_up: &Mutex<CaughtUp>) -> Told {
        let further =
            |(folder, to): &(FileId, SystemTime)| caught_up.lock().read_to(*folder, *to, self.now);
        Told::Filled {
            caught_up: self.number.zip(self.to).filter(further),
            found: self.found,
            make: self.make,
            every: self.every.filter(|_| self.left.is_empty()),
        }
    }
}

/// What it found out.
enum Told {
    Looks(Vec<(PathBuf, Look)>),
    Drive {
        drive: String,
        looks: Vec<(PathBuf, Look)>,
        took: Duration,
    },
    Kept {
        found: Vec<(PathBuf, Vec<Mark>)>,
        make: bool,
    },
    /// As [`Self::Kept`], the last of a folder, whose items were asked up to a time. `every`: all
    /// were, as the list was lost.
    Filled {
        found: Vec<(PathBuf, Vec<Mark>)>,
        make: bool,
        caught_up: Option<(FileId, SystemTime)>,
        every: Option<String>,
    },
}

/// What became of a tagged item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// It is there.
    Here,
    /// It is there as another file, which took its place: many programs save that way.
    Replaced,
    /// Something else is there under its name, and it is in the Recycle Bin.
    Another,
    /// It was deleted, and may come back.
    Deleted,
    /// It is somewhere else.
    Moved(PathBuf),
    /// Nobody can tell.
    Unknown,
}

/// Looks for the item that was at `path`, numbered `file`. Background thread.
pub(crate) fn look(fs: &dyn Fs, shell: &dyn Shell, path: &Path, file: Option<FileId>) -> Look {
    if fs.stat(path).is_ok() {
        return match (file, shell.file_id(path)) {
            // Another drive has the letter now: this is that one's, and says nothing of the item.
            (Some(was), Some(is)) if was.volume != is.volume => Look::Unknown,
            (Some(was), Some(is)) if was != is => match shell.locate(was, path) {
                // Beside it is the backup a program made as it saved.
                Whereabouts::At(to) if to.parent() != path.parent() => Look::Moved(to),
                Whereabouts::Recycled => Look::Another,
                _ => Look::Replaced,
            },
            _ => Look::Here,
        };
    }
    match file.map(|file| shell.locate(file, path)) {
        Some(Whereabouts::At(to)) => Look::Moved(to),
        Some(Whereabouts::Recycled | Whereabouts::Gone) => Look::Deleted,
        Some(Whereabouts::Unknown) | None => Look::Unknown,
    }
}

/// The items of `tagged`, all in the folder keyed `folder`, that `entries` lists though they are
/// gone as far as is known, or the other way round.
fn out_of_step(folder: &str, entries: &[Entry], tagged: Vec<Item>) -> Vec<Sought> {
    let keyed: HashSet<String> = tagged
        .iter()
        .map(|item| arke_core::path::key(&item.path))
        .collect();
    let mut listed = HashSet::new();
    for entry in entries {
        let key = row_key(folder, &entry.name);
        if keyed.contains(&key) {
            listed.insert(key);
            if listed.len() == keyed.len() {
                break;
            }
        }
    }
    tagged
        .into_iter()
        .filter(|item| listed.contains(&arke_core::path::key(&item.path)) == item.gone)
        .map(|item| (item.path, item.file))
        .collect()
}

/// Answers what is asked until nobody listens. Meanwhile it fills in the folders shown, the one
/// shown last first.
fn run(
    fs: &dyn Fs,
    shell: &dyn Shell,
    caught_up: &Mutex<CaughtUp>,
    asked: &flume::Receiver<Ask>,
    tell: &flume::Sender<Told>,
) {
    let mut fills: Vec<Filling> = Vec::new();
    loop {
        let ask = if fills.is_empty() {
            let Ok(ask) = asked.recv() else {
                return;
            };
            Some(ask)
        } else {
            match asked.try_recv() {
                Ok(ask) => Some(ask),
                Err(flume::TryRecvError::Empty) => None,
                Err(flume::TryRecvError::Disconnected) => return,
            }
        };
        let told = match ask {
            Some(Ask::Fill(fill)) => {
                fills.extend(Filling::start(fill, shell, caught_up));
                continue;
            }
            Some(Ask::Folder {
                folder,
                entries,
                tagged,
            }) => Told::Looks(looks(fs, shell, out_of_step(&folder, &entries, tagged))),
            Some(Ask::Drive { drive, tagged }) => {
                let start = Instant::now();
                let looks = looks(fs, shell, tagged);
                Told::Drive {
                    drive,
                    looks,
                    took: start.elapsed(),
                }
            }
            Some(Ask::Kept { paths, make }) => Told::Kept {
                found: kept(shell, paths),
                make,
            },
            None => {
                let Some(mut fill) = fills.pop() else {
                    continue;
                };
                if fill.ask_next(shell) {
                    // As much at once as was found while the last was taken in.
                    let found = if tell.is_empty() {
                        std::mem::take(&mut fill.found)
                    } else {
                        Vec::new()
                    };
                    let make = fill.make;
                    fills.push(fill);
                    if found.is_empty() {
                        continue;
                    }
                    Told::Kept { found, make }
                } else {
                    fill.end(caught_up)
                }
            }
        };
        if tell.send(told).is_err() {
            return;
        }
    }
}

fn looks(fs: &dyn Fs, shell: &dyn Shell, sought: Vec<Sought>) -> Vec<(PathBuf, Look)> {
    let look = |(path, file): Sought| {
        let look = look(fs, shell, &path, file);
        (path, look)
    };
    sought.into_iter().map(look).collect()
}

/// The tags kept with the items at `paths`, of those that have some.
fn kept(shell: &dyn Shell, paths: Vec<PathBuf>) -> Vec<(PathBuf, Vec<Mark>)> {
    let with_marks = |path: PathBuf| {
        let marks = shell.kept_tags(&path);
        (path, marks)
    };
    paths
        .into_iter()
        .map(with_marks)
        .filter(|(_, marks)| !marks.is_empty())
        .collect()
}

/// The thread, and what was asked of it.
#[derive(Default)]
pub(super) struct Outside {
    asks: Option<flume::Sender<Ask>>,
    drives: HashMap<String, Looked>,
}

impl TagStore {
    fn ask(&mut self, ask: Ask, cx: &Context<Self>) {
        let Some((fs, shell)) = self.disk.clone() else {
            return;
        };
        let asks = self.outside.asks.get_or_insert_with(|| {
            let (asks, asked) = flume::unbounded::<Ask>();
            let (tell, told) = flume::unbounded::<Told>();
            let caught_up = Arc::clone(&self.caught_up);
            crate::explorer::spawn_thread("tags-outside", move || {
                run(fs.as_ref(), shell.as_ref(), &caught_up, &asked, &tell);
            });
            cx.spawn(async move |this, cx| {
                while let Ok(told) = told.recv_async().await {
                    if this.update(cx, |store, cx| store.told(told, cx)).is_err() {
                        return;
                    }
                }
            })
            .detach();
            asks
        });
        if asks.send(ask).is_err() {
            self.outside.asks = None;
        }
    }

    fn told(&mut self, told: Told, cx: &mut Context<Self>) {
        match told {
            Told::Looks(looks) => self.found(looks, cx),
            Told::Drive { drive, looks, took } => {
                let at = Instant::now();
                self.outside.drives.insert(drive, Looked::Done { at, took });
                self.found(looks, cx);
            }
            Told::Kept { found, make } => self.adopt(found, make, cx),
            Told::Filled {
                found,
                make,
                caught_up,
                every,
            } => {
                // First what was found: were it lost, nobody would ask for it again.
                self.adopt(found, make, cx);
                if let Some((folder, to)) = caught_up {
                    let line = Line::CaughtUp { folder, to };
                    self.append(lines_text([line]));
                }
                if let (Some(looked), Some(folder)) = (&mut self.looking, every) {
                    looked.insert(folder);
                }
            }
        }
    }

    /// The folder at `path` is shown and lists `entries`: what changed in it since the list of
    /// tags was last told is made up for. `false` while that isn't known yet.
    pub(crate) fn folder_listed(
        &mut self,
        path: &Path,
        entries: &Arc<Vec<Entry>>,
        cx: &Context<Self>,
    ) -> bool {
        if !self.loaded {
            return false;
        }
        if self.disk.is_none() || arke_core::site::off_disk(path) {
            return true;
        }
        let folder = arke_core::path::key(path);
        let tagged: Vec<Item> = self
            .items
            .directly_in(&folder)
            .map(|(_, item)| item.clone())
            .collect();
        if !tagged.is_empty() {
            let ask = Ask::Folder {
                folder,
                entries: Arc::clone(entries),
                tagged,
            };
            self.ask(ask, cx);
        }
        true
    }

    /// The folder at `path` was listed afresh, as `entries`: the tags of what came to it since it
    /// was last asked are taken in, for as long as what is returned is held.
    pub(crate) fn fill(
        &mut self,
        path: &Path,
        entries: &Arc<Vec<Entry>>,
        cx: &Context<Self>,
    ) -> Option<Arc<()>> {
        if !self.worth_asking(cx) || arke_core::site::off_disk(path) {
            return None;
        }
        let folder = arke_core::path::key(path);
        let lost = self.looking.as_ref();
        let every = lost.is_some_and(|looked| !looked.contains(&folder));
        let network = arke_core::fs::is_network_path(path);
        if network && !every {
            return None;
        }
        let shown = Arc::new(());
        let fill = Fill {
            folder: path.to_path_buf(),
            entries: Arc::clone(entries),
            every: every.then_some(folder),
            network,
            shown: Arc::downgrade(&shown),
        };
        self.ask(Ask::Fill(fill), cx);
        Some(shown)
    }

    /// A folder of `path`'s drive is shown, or its window came to the front: the tagged items of
    /// that drive are looked at, unless they just were.
    pub(crate) fn look_at_drive(&mut self, path: &Path, cx: &Context<Self>) {
        let on_this_pc = !arke_core::site::off_disk(path) && !arke_core::fs::is_network_path(path);
        let Some(drive) = path.ancestors().last().filter(|_| on_this_pc) else {
            return;
        };
        if self.items.is_empty() || self.disk.is_none() {
            return;
        }
        let drive = arke_core::path::key(drive);
        let not_yet = match self.outside.drives.get(&drive) {
            None => false,
            Some(Looked::Now) => true,
            Some(Looked::Done { at, took }) => at.elapsed() < *took * WORTH,
        };
        if not_yet {
            return;
        }
        let tagged = self.items.all_below(&drive);
        self.outside.drives.insert(drive.clone(), Looked::Now);
        self.ask(Ask::Drive { drive, tagged }, cx);
    }

    /// Whether the items asked for could say something the list doesn't know: with no tags made
    /// there is nothing to look for.
    fn worth_asking(&self, cx: &Context<Self>) -> bool {
        self.loaded && self.disk.is_some() && !tags(cx).is_empty()
    }

    /// Items at `paths` appeared: the tags they come with are taken in.
    pub(crate) fn appeared(&mut self, paths: Vec<PathBuf>, cx: &Context<Self>) {
        let unknown = |path: &PathBuf| {
            let known = self.items.get(&arke_core::path::key(path));
            can_tag(path) && known.is_none_or(|item| item.gone)
        };
        if !self.worth_asking(cx) {
            return;
        }
        let paths: Vec<PathBuf> = paths.into_iter().filter(unknown).collect();
        if let Some(first) = paths.first() {
            // A name nobody here has a tag of isn't taken from a shared folder: it may be
            // someone else's.
            let make = !arke_core::fs::is_network_path(first);
            self.ask(Ask::Kept { paths, make }, cx);
        }
    }

    /// Takes in what became of items.
    pub(super) fn found(&mut self, looked: Vec<(PathBuf, Look)>, cx: &mut Context<Self>) {
        let revision = self.items.revision();
        let mut again = Vec::new();
        for (path, look) in looked {
            match look {
                Look::Here => self.items.set_gone(&path, false),
                Look::Replaced => {
                    self.items.set_gone(&path, false);
                    // The new file knows nothing of its tags yet.
                    again.push(path);
                }
                Look::Another => self.items.forget(&path),
                Look::Deleted => self.items.set_gone(&path, true),
                Look::Moved(to) => {
                    self.items.moved(&[(path, to)]);
                }
                Look::Unknown => {}
            }
        }
        if !again.is_empty() {
            self.keep(again, cx);
        }
        if self.items.revision() != revision {
            self.changed(cx);
        }
    }

    /// Items were found that say they have tags the list doesn't know of. `make`: a tag nobody
    /// here has is made.
    fn adopt(&mut self, found: Vec<(PathBuf, Vec<Mark>)>, make: bool, cx: &mut Context<Self>) {
        let revision = self.items.revision();
        for (path, marks) in found {
            let key = arke_core::path::key(&path);
            // What the list says holds: it is the newer of the two.
            if self.items.get(&key).is_some_and(|item| !item.gone) {
                continue;
            }
            for mark in marks {
                let known = arke_core::tags::named(&tags(cx), &mark.name).map(|tag| tag.id);
                let id = match known {
                    Some(id) => Some(id),
                    None if make => self.make_tag(&mark.name, mark.color, cx),
                    None => None,
                };
                if let Some(id) = id {
                    self.items.set([path.as_path()], id, true);
                }
            }
        }
        if self.items.revision() != revision {
            self.changed(cx);
        }
    }
}
