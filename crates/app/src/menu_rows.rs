// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs' items in the context menu were the last time, for each kind of item
//! right-clicked (`.zip`, a folder, a folder's empty space): the next menu of that kind is drawn
//! with them as it opens, and the real ones take their places as they are read
//! (`explorer/menu/recall.rs`).
//!
//! What is kept of an item is what it said, its icon and its access key. Names of files are out
//! of it (`menu_names.rs`). An item that didn't come back is forgotten at once, as a program's is
//! that was uninstalled: only a number made of its text stays a while, which tells that it comes
//! and goes ([`Unsure`]). At most [`KINDS`] kinds are kept, the latest, with [`ROWS`] items each
//! and [`PICTURES`] bytes of icons together; on disk, where bytes take two letters, about 1 MB at
//! most and some tens of KB in practice.
//!
//! On disk (`menu-rows.json` in the cache folder) for the next start, an updated Arke's too, unless
//! "Remember folders you visit" is off (#977): which kinds are in it says what was right-clicked.
//! A file that can't be read, or of another format, is ignored. Only a change is written, a moment
//! later, on a thread of its own; nothing here waits for the disk.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;

use gpui::RenderImage;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::media::MenuIcon;
use crate::menu_pin_looks::{picture, pixels, same};
use crate::shell::Access;
use crate::shell::menu_handler::{BARE_KIND, is_plain_kind};

/// Most kinds of items kept.
const KINDS: usize = 24;
/// Most items kept of one.
const ROWS: usize = 40;
/// Most bytes of icons kept of all.
const PICTURES: usize = 512 * 1024;
/// The longest side of an icon kept: menu icons are 16 to 32 px, at any scale.
const ICON_SIDE: u16 = 64;
/// The longest text kept, in characters.
const TEXT: usize = 200;
/// An item that comes and goes is shown before it is read again once it was there in this many
/// menus in a row.
const SURE_AFTER: u8 = 3;
/// And is no longer known as one that does after this many without it.
const FORGET_AFTER: u8 = 20;
/// The format of the file. One of another number is ignored, not converted: it is learned again
/// with the next menus.
const FORMAT: u32 = 1;
/// The write waits this long, so what one menu teaches is written once.
const SAVE_AFTER: Duration = Duration::from_secs(2);

/// An item as it was.
#[derive(Clone, PartialEq)]
pub(crate) struct Row {
    /// What it said, without names of files: what it is known by, too.
    pub(crate) text: String,
    pub(crate) submenu: bool,
    pub(crate) enabled: bool,
    pub(crate) access: Option<Access>,
    pub(crate) icon: Option<MenuIcon>,
    /// It was read on its own beside the Windows menu, which leaves it out (#809): it may come
    /// after that one is in.
    pub(crate) apart: bool,
}

impl Row {
    fn number(&self) -> u64 {
        number(&self.text, self.submenu)
    }
}

/// A number for an item that says `text`, the same one in every version of Arke (FNV-1a).
fn number(text: &str, submenu: bool) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.bytes().chain([u8::from(submenu)]) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// A place in the menu: an item, or a line between two groups of them.
#[derive(Clone, PartialEq)]
pub(crate) enum Place {
    Row(Row),
    Line,
}

/// An item that was missing once, so the kind of item alone doesn't say whether it is there (a
/// version control program's, in folders that aren't a repository, #325).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Unsure {
    /// [`Row::number`]: its text isn't kept.
    row: u64,
    /// Menus in a row that had it since.
    shown: u8,
    /// Menus in a row that hadn't.
    missed: u8,
}

/// What is known of the menus of one kind of item.
#[derive(Clone, Default)]
pub(crate) struct Layout {
    /// What the next one opens with.
    pub(crate) places: Vec<Place>,
    unsure: Vec<Unsure>,
}

impl Layout {
    /// Tests: what is known after a menu that had `places`.
    #[cfg(test)]
    pub(crate) fn of(places: Vec<Place>) -> Self {
        Self::after(None, places, true)
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = (usize, &Row)> {
        let places = self.places.iter().enumerate();
        places.filter_map(|(ix, place)| match place {
            Place::Row(row) => Some((ix, row)),
            Place::Line => None,
        })
    }

    /// What is known after a menu that had the items `now`, in Windows' order, where `before` was
    /// known as it opened. `all_in`: no item read on its own comes any more, so one of those that
    /// isn't in `now` was missing, too.
    fn after(before: Option<&Self>, now: Vec<Place>, all_in: bool) -> Self {
        let Some(before) = before else {
            let mut first = Self {
                places: now,
                unsure: Vec::new(),
            };
            first.tidy();
            return first;
        };
        let now = Self {
            places: now,
            unsure: Vec::new(),
        };
        let here: HashSet<u64> = now.rows().map(|(_, row)| row.number()).collect();
        let mut unsure: Vec<Unsure> = Vec::new();
        for known in &before.unsure {
            let mut next = *known;
            if here.contains(&known.row) {
                next.shown = known.shown.saturating_add(1);
                next.missed = 0;
            } else {
                next.shown = 0;
                next.missed = known.missed.saturating_add(1);
            }
            if next.shown < SURE_AFTER && next.missed < FORGET_AFTER {
                unsure.push(next);
            }
        }
        let mut still_to_come = Vec::new();
        for (_, row) in before.rows().filter(|(_, r)| !here.contains(&r.number())) {
            if row.apart && !all_in {
                still_to_come.push(Place::Row(row.clone()));
            } else {
                unsure.push(Unsure {
                    row: row.number(),
                    shown: 0,
                    missed: 0,
                });
            }
        }
        let sure = |place: &Place| match place {
            Place::Row(row) => !unsure.iter().any(|u| u.row == row.number()),
            Place::Line => true,
        };
        let mut places: Vec<Place> = now.places.into_iter().filter(sure).collect();
        if !still_to_come.is_empty() {
            places.push(Place::Line);
            places.extend(still_to_come);
        }
        let mut next = Self { places, unsure };
        next.tidy();
        next
    }

    /// No more than [`ROWS`], and no line at an end or beside another.
    fn tidy(&mut self) {
        let mut tidy: Vec<Place> = Vec::with_capacity(self.places.len());
        for place in self.places.drain(..) {
            let line = matches!(place, Place::Line);
            if line && tidy.last().is_none_or(|last| matches!(last, Place::Line)) {
                continue;
            }
            tidy.push(place);
        }
        tidy.truncate(ROWS);
        if matches!(tidy.last(), Some(Place::Line)) {
            tidy.pop();
        }
        self.places = tidy;
    }

    /// Whether `other` is worth a write after this one. Not that an item that comes and goes was
    /// missing once more: every menu would be.
    fn differs(&self, other: &Self) -> bool {
        let unsure = |layout: &Self| -> Vec<(u64, u8)> {
            layout.unsure.iter().map(|u| (u.row, u.shown)).collect()
        };
        self.places != other.places || unsure(self) != unsure(other)
    }
}

/// What is known, the kind used last first.
struct Memory {
    kinds: Vec<(String, Layout)>,
    /// Whether it may be written down; `None` until the settings, which say so, are read.
    keep: Option<bool>,
    /// There is a file.
    on_disk: bool,
    unsaved: bool,
}

static MEMORY: Mutex<Memory> = Mutex::new(Memory {
    kinds: Vec::new(),
    keep: None,
    on_disk: false,
    unsaved: false,
});
/// A write is already on its way.
static SAVING: AtomicBool = AtomicBool::new(false);

/// What the menus of `kind` are known to have.
pub(crate) fn recall(kind: &str) -> Option<Layout> {
    MEMORY
        .lock()
        .kinds
        .iter()
        .find(|(known, _)| known == kind)
        .map(|(_, layout)| layout.clone())
}

/// Whether anything is known of the menus of `kind`.
#[cfg(any(windows, test))]
pub(crate) fn knows(kind: &str) -> bool {
    MEMORY.lock().kinds.iter().any(|(known, _)| known == kind)
}

/// What the menu of a file of `kind`, of which nothing is known, most likely has (#2394): the
/// items every file's menu has. Those are the ones of a file without a type, or, while that menu
/// isn't known, the ones all the types known have, of which it takes two to tell. `None` for what
/// isn't one file.
pub(crate) fn guess(kind: &str) -> Option<Layout> {
    if !is_file(kind) {
        return None;
    }
    if let Some(any) = recall(BARE_KIND) {
        return Some(any);
    }
    let memory = MEMORY.lock();
    let mut files = (memory.kinds.iter())
        .filter(|(known, _)| is_file(known))
        .map(|(_, layout)| layout);
    let first = files.next()?;
    let others: Vec<HashSet<u64>> = files
        .map(|layout| layout.rows().map(|(_, row)| row.number()).collect())
        .collect();
    let in_all = |place: &&Place| match place {
        Place::Row(row) => others.iter().all(|rows| rows.contains(&row.number())),
        Place::Line => true,
    };
    let mut common = Layout {
        places: first.places.iter().filter(in_all).cloned().collect(),
        unsure: Vec::new(),
    };
    let enough = !others.is_empty();
    drop(memory);
    common.tidy();
    (enough && !common.places.is_empty()).then_some(common)
}

/// Whether `kind` is that of one file, with nothing else to it.
fn is_file(kind: &str) -> bool {
    kind == BARE_KIND || (kind.starts_with('.') && !kind.contains('|'))
}

/// The menu of an item of `kind` nobody right-clicked had the `places`: known from now on, unless
/// something already is. It goes after the kinds that were right-clicked, and only where there is
/// room.
#[cfg(any(windows, test))]
pub(crate) fn learn(kind: &str, places: Vec<Place>) {
    let mut layout = Layout::after(None, places, true);
    let mut memory = MEMORY.lock();
    let known = memory.kinds.iter().any(|(known, _)| known == kind);
    if known || layout.places.is_empty() || memory.kinds.len() >= KINDS {
        return;
    }
    memory.share_icons(&mut layout);
    memory.kinds.push((kind.to_owned(), layout));
    if memory.bytes() > PICTURES {
        memory.kinds.pop();
        return;
    }
    memory.unsaved = true;
    let save = memory.keep == Some(true);
    drop(memory);
    if save {
        save_soon();
    }
}

/// The items known of the kinds `of` picks, each once, the kinds used last first: what Settings
/// shows of the other programs' items, to be placed among Arke's own (#1431).
pub(crate) fn known_items(of: impl Fn(&str) -> bool) -> Vec<Row> {
    let memory = MEMORY.lock();
    let mut rows: Vec<Row> = Vec::new();
    for (_, layout) in memory.kinds.iter().filter(|(kind, _)| of(kind)) {
        for (_, row) in layout.rows() {
            if !rows
                .iter()
                .any(|r| r.text == row.text && r.submenu == row.submenu)
            {
                rows.push(row.clone());
            }
        }
    }
    drop(memory);
    rows.truncate(ROWS);
    rows
}

/// The icon the item known by `text` had in the last menu with it.
pub(crate) fn icon(text: &str) -> Option<MenuIcon> {
    let memory = MEMORY.lock();
    let found = memory
        .kinds
        .iter()
        .flat_map(|(_, layout)| layout.rows())
        .filter(|(_, row)| row.text == text)
        .find_map(|(_, row)| row.icon.clone());
    drop(memory);
    found
}

/// Whether the item known by `text` was a submenu in a menu with it.
pub(crate) fn is_submenu(text: &str) -> bool {
    let memory = MEMORY.lock();
    let found = memory
        .kinds
        .iter()
        .flat_map(|(_, layout)| layout.rows())
        .any(|(_, row)| row.submenu && row.text == text);
    drop(memory);
    found
}

/// A menu of `kind` had the items `now`; `before` was known as it opened (see [`Layout::after`]).
/// May be told again of the same menu as more of it comes in.
pub(crate) fn remember(kind: &str, before: Option<&Layout>, now: Vec<Place>, all_in: bool) {
    let layout = Layout::after(before, now, all_in);
    let mut memory = MEMORY.lock();
    memory.put(kind, layout);
    let save = memory.unsaved && memory.keep == Some(true);
    drop(memory);
    if save {
        save_soon();
    }
}

impl Memory {
    fn put(&mut self, kind: &str, mut layout: Layout) {
        self.share_icons(&mut layout);
        let known = self.kinds.iter().position(|(known, _)| known == kind);
        let before = known.map(|at| self.kinds.remove(at).1);
        self.unsaved |= before.is_none_or(|before| before.differs(&layout));
        self.kinds.insert(0, (kind.to_owned(), layout));
        self.kinds.truncate(KINDS);
        while self.kinds.len() > 1 && self.bytes() > PICTURES {
            self.kinds.pop();
        }
    }

    fn icons(&self) -> impl Iterator<Item = &MenuIcon> {
        let rows = self.kinds.iter().flat_map(|(_, layout)| layout.rows());
        rows.filter_map(|(_, row)| row.icon.as_ref())
    }

    /// The same picture is kept once, whichever kinds have an item with it: most programs' items
    /// are in the menu of every file.
    fn share_icons(&self, layout: &mut Layout) {
        for place in &mut layout.places {
            let Place::Row(Row {
                icon: Some(icon), ..
            }) = place
            else {
                continue;
            };
            let new = icon.original();
            let have = (self.icons()).find(|have| Arc::ptr_eq(have.original(), new));
            let have = have.or_else(|| self.icons().find(|have| same(have.original(), new)));
            if let Some(have) = have {
                *icon = have.clone();
            }
        }
    }

    fn bytes(&self) -> usize {
        let mut seen = HashSet::new();
        self.icons()
            .map(MenuIcon::original)
            .filter(|icon| seen.insert(Arc::as_ptr(icon)))
            .map(|icon| icon.as_bytes(0).map_or(0, <[u8]>::len))
            .sum()
    }
}

/// Whether the items may be kept for the next start: follows the setting that lets Arke remember
/// the folders visited. Turned off, the file goes.
pub(crate) fn keep(keep: bool) {
    let mut memory = MEMORY.lock();
    memory.keep = Some(keep);
    let save = if keep { memory.unsaved } else { memory.on_disk };
    drop(memory);
    if save {
        save_soon();
    }
}

/// Reads what was written down, for the kinds not known yet, once; it has been when this returns.
/// Background thread, at startup.
pub(crate) fn load() {
    static READ: Once = Once::new();
    if !cfg!(test) {
        READ.call_once(read_saved);
    }
}

fn read_saved() {
    let Some(text) = crate::paths::menu_rows_file().and_then(|f| std::fs::read(f).ok()) else {
        return;
    };
    let saved = from_text(&text);
    if saved.is_none() {
        log::info!("what the menus had can't be read; learned again");
    }
    let mut memory = MEMORY.lock();
    memory.on_disk = true;
    for (kind, layout) in saved.into_iter().flatten() {
        if memory.kinds.len() < KINDS && !memory.kinds.iter().any(|(known, _)| *known == kind) {
            memory.kinds.push((kind, layout));
        }
    }
    let gone = memory.keep == Some(false);
    drop(memory);
    if gone {
        save_soon();
    }
}

/// Writes the file a moment later, or takes it away.
fn save_soon() {
    if cfg!(test) || SAVING.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::platform::spawn_thread("menu-rows-save", || {
        std::thread::sleep(SAVE_AFTER);
        SAVING.store(false, Ordering::Release);
        let Some(path) = crate::paths::menu_rows_file() else {
            return;
        };
        let mut memory = MEMORY.lock();
        let keep = memory.keep == Some(true);
        memory.unsaved = false;
        memory.on_disk = keep;
        let kinds = if keep {
            memory.kinds.clone()
        } else {
            Vec::new()
        };
        drop(memory);
        if !keep {
            let _ = std::fs::remove_file(path);
            return;
        }
        let Ok(text) = to_text(&kinds) else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written whole, then put in place: a crash midway leaves the old file.
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = arke_core::fs::replace_file(&path, &tmp, text) {
            log::warn!("what the menus had is not saved: {e}");
        }
    });
}

/// The file.
#[derive(Serialize, Deserialize)]
struct Saved {
    format: u32,
    /// Each picture once: its width, height and pixels, as GPUI holds them, in hex.
    icons: Vec<(u16, u16, String)>,
    kinds: Vec<SavedKind>,
}

#[derive(Serialize, Deserialize)]
struct SavedKind {
    kind: String,
    /// `null` is a line.
    places: Vec<Option<SavedRow>>,
    unsure: Vec<Unsure>,
}

#[derive(Serialize, Deserialize)]
struct SavedRow {
    text: String,
    submenu: bool,
    enabled: bool,
    access: Option<Access>,
    /// Which of the icons.
    icon: Option<usize>,
    apart: bool,
}

/// Whether the menus of `kind`, as `recall.rs` names it, may be written down.
fn is_plain(kind: &str) -> bool {
    is_plain_kind(kind.split('|').next().unwrap_or_default())
}

/// `kinds` as the file has them, in no order that says which was used last.
fn to_text(kinds: &[(String, Layout)]) -> serde_json::Result<String> {
    let kinds: Vec<&(String, Layout)> = kinds.iter().filter(|(kind, _)| is_plain(kind)).collect();
    let mut icons: Vec<&Arc<RenderImage>> = Vec::new();
    for (_, row) in kinds.iter().flat_map(|(_, layout)| layout.rows()) {
        if let Some(icon) = row.icon.as_ref().map(MenuIcon::original)
            && pixels(icon, ICON_SIDE).is_some()
            && !icons.iter().any(|have| Arc::ptr_eq(have, icon))
        {
            icons.push(icon);
        }
    }
    let number_of = |icon: &MenuIcon| -> Option<usize> {
        let of = |have: &&Arc<RenderImage>| Arc::ptr_eq(have, icon.original());
        icons.iter().position(of)
    };
    let mut kinds: Vec<SavedKind> = kinds
        .iter()
        .map(|(kind, layout)| SavedKind {
            kind: kind.clone(),
            places: layout
                .places
                .iter()
                .map(|place| match place {
                    Place::Line => None,
                    Place::Row(row) => Some(SavedRow {
                        text: row.text.clone(),
                        submenu: row.submenu,
                        enabled: row.enabled,
                        access: row.access,
                        icon: row.icon.as_ref().and_then(number_of),
                        apart: row.apart,
                    }),
                })
                .collect(),
            unsure: layout.unsure.clone(),
        })
        .collect();
    kinds.sort_by(|a, b| a.kind.cmp(&b.kind));
    let pictures = icons.iter().filter_map(|icon| pixels(icon, ICON_SIDE));
    serde_json::to_string(&Saved {
        format: FORMAT,
        icons: pictures
            .map(|(w, h, bytes)| (w, h, arke_core::format::hex(bytes)))
            .collect(),
        kinds,
    })
}

/// What a file says; `None` for one that is damaged or of another format.
fn from_text(text: &[u8]) -> Option<Vec<(String, Layout)>> {
    let saved: Saved = serde_json::from_slice(text).ok()?;
    if saved.format != FORMAT {
        return None;
    }
    let icons = saved
        .icons
        .into_iter()
        .map(|(w, h, hex)| {
            let bytes = arke_core::format::from_hex(&hex)?;
            let whole = bytes.len() == usize::from(w) * usize::from(h) * 4;
            let picture = picture(w, h, bytes, ICON_SIDE).filter(|_| whole)?;
            Some(MenuIcon::new(picture))
        })
        .collect::<Option<Vec<_>>>()?;
    let row = |row: SavedRow| Row {
        access: row.access.filter(|access| access.fits(&row.text)),
        icon: row.icon.and_then(|ix| icons.get(ix).cloned()),
        text: row.text,
        submenu: row.submenu,
        enabled: row.enabled,
        apart: row.apart,
    };
    let kinds = saved.kinds.into_iter().filter(|kind| is_plain(&kind.kind));
    Some(
        kinds
            .take(KINDS)
            .map(|saved| {
                let places = saved.places.into_iter();
                let mut layout = Layout {
                    places: places
                        .map(|place| place.map_or(Place::Line, |r| Place::Row(row(r))))
                        .filter(|place| match place {
                            Place::Row(row) => is_text(&row.text),
                            Place::Line => true,
                        })
                        .collect(),
                    unsure: saved.unsure,
                };
                layout.tidy();
                (saved.kind, layout)
            })
            .collect(),
    )
}

/// Whether `text` is one to keep: not one that was nothing but a file's name, nor a whole story.
pub(crate) fn is_text(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric) && text.chars().nth(TEXT).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> Place {
        Place::Row(Row {
            text: text.to_owned(),
            submenu: false,
            enabled: true,
            access: None,
            icon: None,
            apart: false,
        })
    }

    fn apart(text: &str) -> Place {
        match row(text) {
            Place::Row(row) => Place::Row(Row { apart: true, ..row }),
            Place::Line => Place::Line,
        }
    }

    fn texts(layout: &Layout) -> Vec<&str> {
        let places = layout.places.iter();
        places
            .map(|place| match place {
                Place::Row(row) => row.text.as_str(),
                Place::Line => "-",
            })
            .collect()
    }

    fn icon(fill: u8) -> MenuIcon {
        MenuIcon::new(picture(2, 2, vec![fill; 16], ICON_SIDE).unwrap())
    }

    /// The next menu opens with what this one had, in its order; what didn't come back isn't in
    /// it, and what was new is.
    #[test]
    fn the_next_menu_has_what_the_last_one_had() {
        let first = Layout::after(None, vec![row("A"), Place::Line, row("B")], true);
        assert_eq!(texts(&first), ["A", "-", "B"]);
        let next = Layout::after(Some(&first), vec![row("N"), Place::Line, row("B")], true);
        assert_eq!(texts(&next), ["N", "-", "B"]);
        assert_eq!(next.unsure.len(), 1, "A comes and goes");
        // Lines only between items.
        let lines = vec![Place::Line, row("A"), Place::Line, Place::Line];
        assert_eq!(texts(&Layout::after(None, lines, true)), ["A"]);
    }

    /// An item that was missing once isn't shown early again until it was there three times in a
    /// row, and one that never comes back is forgotten.
    #[test]
    fn an_item_that_comes_and_goes_is_not_shown_early() {
        let both = || vec![row("A"), row("B")];
        let first = Layout::after(None, both(), true);
        let mut known = Layout::after(Some(&first), vec![row("B")], true);
        for shown in [["B"].as_slice(), &["B"], &["A", "B"]] {
            known = Layout::after(Some(&known), both(), true);
            assert_eq!(texts(&known), shown);
        }
        assert!(known.unsure.is_empty());

        known = Layout::after(Some(&first), vec![row("B")], true);
        for _ in 0..FORGET_AFTER {
            assert_eq!(known.unsure.len(), 1);
            let next = Layout::after(Some(&known), vec![row("B")], true);
            assert!(!known.differs(&next) || next.unsure.is_empty(), "no write");
            known = next;
        }
        assert!(known.unsure.is_empty());
    }

    /// An item read on its own isn't missing while it may still come.
    #[test]
    fn an_item_read_on_its_own_is_waited_for() {
        let first = Layout::after(None, vec![row("A"), Place::Line, apart("P")], true);
        let not_yet = Layout::after(Some(&first), vec![row("A")], false);
        assert_eq!(texts(&not_yet), ["A", "-", "P"]);
        let missing = Layout::after(Some(&first), vec![row("A")], true);
        assert_eq!(texts(&missing), ["A"]);
    }

    /// #2394: the menu of a type of file never right-clicked is guessed: what a file without a type
    /// has, or while that isn't known, what the menus of all the types known have. A single one
    /// known tells nothing, and neither does a folder's or a menu of several files.
    #[test]
    fn the_menu_of_a_new_type_is_guessed() {
        let seen = |kind: &str, items: &[&str]| {
            let places = items.iter().map(|text| row(text)).collect();
            remember(kind, None, places, true);
        };
        let guessed = |kind: &str| guess(kind).map(|g| texts(&g).join(" "));
        seen("Directory", &["Scan", "Git"]);
        seen(".zip|several", &["Extract"]);
        seen(".zip", &["Extract", "Scan", "Send"]);
        assert_eq!(guessed(".txt"), None);
        seen(".jpg", &["Scan", "Rotate", "Send"]);
        assert_eq!(guessed(".txt").as_deref(), Some("Scan Send"));
        assert_eq!(guessed(".txt|several"), None);
        assert_eq!(guessed("Drive"), None);

        learn("*", vec![row("Scan"), row("Hash")]);
        assert_eq!(guessed(".txt").as_deref(), Some("Scan Hash"));
        // What was read of an item nobody clicked never takes the place of what was.
        learn(".zip", vec![row("Other")]);
        assert_eq!(texts(&recall(".zip").unwrap())[0], "Extract");
        assert!(knows("*") && !knows(".txt"));
        assert_eq!(known_items(|kind| kind == "*").len(), 2);
    }

    /// Only so many kinds are kept, the latest, and the same icon once.
    #[test]
    fn little_is_kept() {
        let mut memory = Memory {
            kinds: Vec::new(),
            keep: None,
            on_disk: false,
            unsaved: false,
        };
        let with_icon = |fill| match row("A") {
            Place::Row(row) => Place::Row(Row {
                icon: Some(icon(fill)),
                ..row
            }),
            Place::Line => Place::Line,
        };
        for n in 0..KINDS + 5 {
            let layout = Layout::after(None, vec![with_icon(7)], true);
            memory.put(&format!(".e{n}"), layout);
        }
        assert_eq!(memory.kinds.len(), KINDS);
        assert_eq!(memory.kinds[0].0, format!(".e{}", KINDS + 4));
        assert_eq!(memory.bytes(), 16, "one picture for all");
        memory.unsaved = false;
        let again = Layout::after(None, vec![with_icon(7)], true);
        memory.put(&format!(".e{}", KINDS + 4), again);
        assert!(!memory.unsaved, "nothing new to write");

        let many = (0..ROWS + 9).map(|n| row(&n.to_string())).collect();
        assert_eq!(Layout::after(None, many, true).places.len(), ROWS);
    }

    /// What is written down comes back, icons and all. A kind that is a piece of a file's name
    /// isn't written down.
    #[test]
    fn the_file_comes_back_as_it_was() {
        let sign = Place::Row(Row {
            text: "Sign it".into(),
            submenu: true,
            enabled: false,
            access: Some(Access {
                key: 's',
                at: Some(0),
            }),
            icon: Some(icon(9)),
            apart: true,
        });
        let known = Layout::after(None, vec![row("A"), Place::Line, sign], true);
        let known = Layout::after(Some(&known), known.places[1..].to_vec(), true);
        let kinds = [
            (".zip|s".to_owned(), known.clone()),
            (".for anna".to_owned(), known.clone()),
        ];
        let text = to_text(&kinds).unwrap();
        assert!(!text.contains("anna"), "{text}");
        let back = from_text(text.as_bytes()).unwrap();
        assert_eq!(back.len(), 1);
        let (kind, layout) = &back[0];
        assert_eq!(kind, ".zip|s");
        assert_eq!(layout.unsure, known.unsure);
        assert_eq!(texts(layout), ["Sign it"]);
        let Place::Row(row) = &layout.places[0] else {
            panic!("a row");
        };
        assert!(row.submenu && !row.enabled && row.apart);
        assert_eq!(row.access.map(|a| (a.key, a.at)), Some(('s', Some(0))));
        let written = row.icon.as_ref().unwrap();
        assert!(same(written.original(), icon(9).original()));
    }

    /// A damaged file or one of another format is ignored; what is odd in one is left out.
    #[test]
    fn a_file_that_cannot_be_used_is_ignored() {
        assert!(from_text(b"").is_none());
        assert!(from_text(br#"{"format":1,"icons":[],"kinds":[{"#).is_none());
        assert!(from_text(br#"{"format":2,"icons":[],"kinds":[]}"#).is_none());
        let short = br#"{"format":1,"icons":[[2,2,"00"]],"kinds":[]}"#;
        assert!(from_text(short).is_none(), "a picture cut short");
        let odd = r#"{"format":1,"icons":[],"kinds":[{"kind":".zip","unsure":[],"places":[
            null,
            {"text":"…","submenu":false,"enabled":true,"access":null,"icon":null,"apart":false},
            {"text":"é","submenu":false,"enabled":true,"access":{"key":"x","at":1},"icon":7,
             "apart":false}]}]}"#;
        let back = from_text(odd.as_bytes()).unwrap();
        assert_eq!(texts(&back[0].1), ["é"]);
        let Place::Row(row) = &back[0].1.places[0] else {
            panic!("a row");
        };
        assert!(row.access.is_none() && row.icon.is_none());
    }
}
