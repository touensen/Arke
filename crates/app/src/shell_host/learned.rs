// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the menu hosts learn of this PC's menus as they read them (#726). It is Arke's, not a
//! host's, so it stays whatever becomes of the host that learned it, and it is written to disk, so
//! the next start has it too, an updated Arke's as well: a host warmed up with arke.exe's menu only
//! took 2.5 to 9.4 s for its first one on a developer's PC.
//!
//! The file (`menu-learned.json` in the cache folder) has no path in it: of the items right-clicked
//! last it has only the kind (`.zip`, a folder, a folder's empty space), and not even that while
//! "Remember folders you visit" is off in Settings (#977). A host that warms up with a kind it has
//! no item of makes one ([`StandIn`]). A file that can't be read, or of another format, counts as
//! nothing learned.

use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::menu_names;
use crate::platform::context_menu::ReadTiming;
use crate::shell::menu_handler::{
    BACKGROUND_KIND, BARE_KIND, DRIVE_KIND, FOLDER_KIND, is_plain_kind,
};

/// How many kinds of items a host warms up with ([`Learned::recent`]).
const RECENT_KINDS: usize = 3;
/// The kinds everybody right-clicks: a folder, a folder's empty space, and any file. What the menu
/// of a file of no type has, that of every file has.
const COMMON_KINDS: [&str; RECENT_KINDS] = [FOLDER_KIND, BACKGROUND_KIND, BARE_KIND];
/// Most submenus remembered as slow.
pub(super) const SLOW_SUBMENUS_KEPT: usize = 16;
/// Most kinds remembered as given up on.
const STUCK_KINDS_KEPT: usize = 32;
/// A kind given up on is warmed up with again once its menu was read this often since: what hung
/// may have been fixed, or was a drive that was gone.
const FINE_AGAIN: u8 = 3;
/// The format of the file. One of another number is ignored, not converted: it is learned again
/// with the next few menus.
const FORMAT: u32 = 1;
/// The write waits this long, so what one menu teaches is written once.
const SAVE_AFTER: Duration = Duration::from_secs(2);

/// A menu for a host to warm up with: the kind of item (`item_kind_known`), and the one of that
/// kind right-clicked last, if any was since Arke started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Warmer {
    pub(super) kind: String,
    pub(super) path: Option<PathBuf>,
}

/// A kind of item whose menu a host was given up on for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stuck {
    kind: String,
    /// Menus of it read since ([`FINE_AGAIN`]).
    fine: u8,
}

/// See the module's documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Learned {
    /// The kinds of items last right-clicked, latest first: what a host warms up with, so their
    /// extensions are loaded before it is asked for a menu.
    pub(super) recent: Vec<Warmer>,
    /// Labels of submenus that took `DEFER_AFTER` or more to fill when asked while a whole menu
    /// was read: from then on they are left to fill right after the menu is in, so it doesn't wait
    /// on them.
    pub(super) slow: Vec<String>,
    /// Kinds of items whose menu a host was given up on for, or that it ended on: no host warms up
    /// with them, or it could be stuck on the same extension when it is needed (#726).
    pub(super) stuck: Vec<Stuck>,
}

impl Learned {
    pub(super) const fn new() -> Self {
        Self {
            recent: Vec::new(),
            slow: Vec::new(),
            stuck: Vec::new(),
        }
    }

    /// `path`, an item of `kind`, was right-clicked. Whether that is worth a write: another kind
    /// came in, not the same ones in another order, which every other menu would be.
    pub(super) fn right_clicked(&mut self, kind: &str, path: &Path) -> bool {
        let known = self.recent.len();
        self.recent.retain(|w| w.kind != kind);
        let new = self.recent.len() == known;
        self.recent.insert(
            0,
            Warmer {
                kind: kind.to_owned(),
                path: Some(path.to_path_buf()),
            },
        );
        self.recent.truncate(RECENT_KINDS);
        new
    }

    /// What a host warms up with: the kinds last right-clicked, but for those given up on. Fewer
    /// than [`RECENT_KINDS`], as on a new computer, are made up with [`COMMON_KINDS`], those whose
    /// menus aren't known yet (`known`) first (#2394).
    pub(super) fn to_warm_up_with(&self, known: impl Fn(&str) -> bool) -> Vec<Warmer> {
        let recent = self.recent.iter();
        let mut menus: Vec<Warmer> = recent
            .filter(|w| !self.is_stuck(&w.kind))
            .cloned()
            .collect();
        let mut more = COMMON_KINDS;
        more.sort_by_key(|kind| known(kind));
        for kind in more {
            if menus.len() < RECENT_KINDS
                && !self.is_stuck(kind)
                && !menus.iter().any(|w| w.kind == kind)
            {
                menus.push(Warmer {
                    kind: kind.to_owned(),
                    path: None,
                });
            }
        }
        menus
    }

    pub(super) fn is_stuck(&self, kind: &str) -> bool {
        self.stuck.iter().any(|s| s.kind == kind)
    }

    /// A host hung or ended on a menu of `kind`.
    pub(super) fn gave_up_on(&mut self, kind: &str) -> bool {
        let known = self.stuck.iter().position(|s| s.kind == kind);
        if let Some(at) = known {
            return std::mem::take(&mut self.stuck[at].fine) != 0;
        }
        if self.stuck.len() >= STUCK_KINDS_KEPT {
            self.stuck.remove(0);
        }
        self.stuck.push(Stuck {
            kind: kind.to_owned(),
            fine: 0,
        });
        true
    }

    /// A menu of `kind` was read.
    pub(super) fn read_well(&mut self, kind: &str) -> bool {
        let Some(at) = self.stuck.iter().position(|s| s.kind == kind) else {
            return false;
        };
        self.stuck[at].fine += 1;
        if self.stuck[at].fine >= FINE_AGAIN {
            self.stuck.remove(at);
        }
        true
    }

    /// Adds what an earlier Arke wrote down, after what this one has learned already.
    pub(super) fn add_saved(&mut self, saved: Self) {
        for warmer in saved.recent {
            if self.recent.len() < RECENT_KINDS
                && !self.recent.iter().any(|w| w.kind == warmer.kind)
            {
                self.recent.push(warmer);
            }
        }
        for label in saved.slow {
            if self.slow.len() < SLOW_SUBMENUS_KEPT && !self.slow.contains(&label) {
                self.slow.push(label);
            }
        }
        for stuck in saved.stuck {
            if !self.is_stuck(&stuck.kind) {
                self.stuck.push(stuck);
            }
        }
    }
}

/// The file. No paths: see the module's documentation.
#[derive(Serialize, Deserialize)]
struct Saved {
    format: u32,
    kinds: Vec<String>,
    slow: Vec<String>,
    stuck: Vec<Stuck>,
}

/// `learned` as the file has it: kinds of items that were right-clicked only if `keep_kinds`.
fn to_text(learned: &Learned, keep_kinds: bool) -> serde_json::Result<String> {
    let kept = |kind: &str| keep_kinds && is_plain_kind(kind);
    let recent = learned.recent.iter().filter(|w| kept(&w.kind));
    let stuck = learned.stuck.iter().filter(|s| kept(&s.kind));
    serde_json::to_string(&Saved {
        format: FORMAT,
        kinds: recent.map(|w| w.kind.clone()).collect(),
        slow: learned.slow.clone(),
        stuck: stuck.cloned().collect(),
    })
}

/// What a file says; `None` for one that is damaged or of another format.
fn from_text(text: &[u8]) -> Option<Learned> {
    let saved: Saved = serde_json::from_slice(text).ok()?;
    if saved.format != FORMAT {
        return None;
    }
    let kinds = saved.kinds.into_iter().filter(|kind| is_plain_kind(kind));
    Some(Learned {
        recent: kinds
            .map(|kind| Warmer { kind, path: None })
            .take(RECENT_KINDS)
            .collect(),
        slow: saved.slow.into_iter().take(SLOW_SUBMENUS_KEPT).collect(),
        stuck: saved
            .stuck
            .into_iter()
            .filter(|s| is_plain_kind(&s.kind))
            .take(STUCK_KINDS_KEPT)
            .collect(),
    })
}

/// What was learned, and what is to happen to it.
struct Kept {
    learned: Learned,
    /// Whether kinds of items that were right-clicked may be written down; `None` until the
    /// settings, which say so, are read. Nothing is written before that.
    keep_kinds: Option<bool>,
    /// The file has such kinds in it.
    kinds_on_disk: bool,
    unsaved: bool,
}

static LEARNED: Mutex<Kept> = Mutex::new(Kept {
    learned: Learned::new(),
    keep_kinds: None,
    kinds_on_disk: false,
    unsaved: false,
});
/// A write is already on its way.
static SAVING: AtomicBool = AtomicBool::new(false);

/// What has been learned so far.
#[cfg(test)]
pub(super) fn now() -> Learned {
    LEARNED.lock().learned.clone()
}

/// Changes what was learned with `f`, which says whether that is worth a write.
fn change(f: impl FnOnce(&mut Learned) -> bool) {
    let mut kept = LEARNED.lock();
    let changed = f(&mut kept.learned);
    kept.unsaved |= changed;
    let save = kept.unsaved && kept.keep_kinds.is_some();
    drop(kept);
    if save {
        save_soon();
    }
}

/// `path`, an item of `kind`, was right-clicked.
pub(super) fn right_clicked(kind: &str, path: &Path) {
    change(|learned| learned.right_clicked(kind, path));
}

/// A host hung or ended on a menu of `kind`.
pub(super) fn gave_up_on(kind: &str) {
    change(|learned| learned.gave_up_on(kind));
}

/// A menu of `kind` was read.
pub(super) fn read_well(kind: &str) {
    change(|learned| learned.read_well(kind));
}

/// Remembers the submenus that were slow to fill in a menu for `paths`, read as `timing` says, and
/// returns the ones that weren't known. One named after an item isn't one of them: no other menu
/// has it.
pub(super) fn slow_to_fill(timing: &ReadTiming, paths: &[PathBuf]) -> Vec<String> {
    if timing.submenus.is_empty() {
        return Vec::new();
    }
    let names = menu_names::of_items(paths.iter().map(PathBuf::as_path));
    let mut timing = timing.clone();
    timing
        .submenus
        .retain(|(label, _)| menu_names::cut(label, &names) == label.trim());
    let mut added = Vec::new();
    change(|learned| {
        added = super::learn_slow_submenus(&mut learned.slow, &timing);
        !added.is_empty()
    });
    added
}

/// The submenus not to wait for.
pub(super) fn slow() -> Vec<String> {
    LEARNED.lock().learned.slow.clone()
}

pub(super) fn to_warm_up_with() -> Vec<Warmer> {
    let learned = LEARNED.lock().learned.clone();
    learned.to_warm_up_with(crate::menu_rows::knows)
}

pub(super) fn is_stuck(kind: &str) -> bool {
    LEARNED.lock().learned.is_stuck(kind)
}

/// Reads what an earlier Arke learned, once. Background thread.
pub(super) fn load() {
    static READ: Once = Once::new();
    READ.call_once(|| {
        if cfg!(test) {
            return;
        }
        let Some(text) = crate::paths::menu_learned_file().and_then(|f| std::fs::read(f).ok())
        else {
            return;
        };
        let Some(saved) = from_text(&text) else {
            log::info!("menu host: what was learned before can't be read; learned again");
            return;
        };
        log::debug!(
            "menu host: learned before: kinds {:?}, {} slow submenus, {} kinds given up on",
            saved.recent.iter().map(|w| &w.kind).collect::<Vec<_>>(),
            saved.slow.len(),
            saved.stuck.len()
        );
        let mut kept = LEARNED.lock();
        kept.kinds_on_disk = !(saved.recent.is_empty() && saved.stuck.is_empty());
        kept.learned.add_saved(saved);
        drop(kept);
        follow_the_setting();
    });
}

/// Whether kinds of items that were right-clicked are written down: follows the setting that lets
/// Arke remember the folders visited.
pub(super) fn keep_kinds(keep: bool) {
    LEARNED.lock().keep_kinds = Some(keep);
    follow_the_setting();
}

/// Writes down what waited for the setting. Turned off, the kinds written down before go: from the
/// file, and from what the next host warms up with.
fn follow_the_setting() {
    let mut kept = LEARNED.lock();
    if kept.keep_kinds == Some(false) && kept.kinds_on_disk {
        kept.learned.recent.retain(|w| w.path.is_some());
        kept.unsaved = true;
    }
    let save = kept.unsaved && kept.keep_kinds.is_some();
    drop(kept);
    if save {
        save_soon();
    }
}

/// Writes the file a moment later, on a thread of its own.
fn save_soon() {
    if cfg!(test) || SAVING.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::platform::spawn_thread("menu-learned-save", || {
        std::thread::sleep(SAVE_AFTER);
        SAVING.store(false, Ordering::Release);
        let mut kept = LEARNED.lock();
        let keep = kept.keep_kinds == Some(true);
        kept.unsaved = false;
        kept.kinds_on_disk = keep;
        let text = to_text(&kept.learned, keep);
        drop(kept);
        let (Some(path), Ok(text)) = (crate::paths::menu_learned_file(), text) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written whole, then put in place: a crash midway leaves the old file.
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = arke_core::fs::replace_file(&path, &tmp, text) {
            log::warn!("menu host: what was learned is not saved: {e}");
        }
    });
}

/// An item for a host to read a menu of, to warm up with a [`Warmer`]: the one right-clicked last
/// while it is still there, else one Arke has or makes. An empty file is enough: the extensions
/// are found by its type, and loaded.
pub(super) struct StandIn {
    pub(super) path: PathBuf,
    /// The menu is that of the folder's empty space.
    pub(super) background: bool,
    /// An empty file made for this, removed again.
    made: bool,
}

/// Types of files that can be run. No such file is made up, not even an empty one: security
/// software looks at who writes them. Arke's own program stands in.
const RUN: [&str; 28] = [
    ".exe", ".com", ".scr", ".pif", ".bat", ".cmd", ".ps1", ".psm1", ".vbs", ".vbe", ".js", ".jse",
    ".wsf", ".wsh", ".hta", ".msi", ".msp", ".msix", ".appx", ".reg", ".cpl", ".dll", ".sys",
    ".ocx", ".drv", ".jar", ".lnk", ".url",
];

impl StandIn {
    /// `exe` is Arke's program; files are made in `dir`.
    pub(super) fn of(warmer: &Warmer, exe: &Path, dir: &Path) -> Option<Self> {
        let background = warmer.kind == BACKGROUND_KIND;
        let there = |path: PathBuf| Self {
            path,
            background,
            made: false,
        };
        let last = warmer.path.as_ref();
        if let Some(path) = last.filter(|path| path.symlink_metadata().is_ok()) {
            return Some(there(path.clone()));
        }
        let kind = warmer.kind.as_str();
        if kind == DRIVE_KIND {
            return exe.ancestors().last().map(|root| there(root.into()));
        }
        if RUN.contains(&kind) {
            return Some(there(exe.into()));
        }
        if !is_plain_kind(kind) {
            return None;
        }
        std::fs::create_dir_all(dir).ok()?;
        if background || kind == FOLDER_KIND {
            return Some(there(dir.into()));
        }
        let ext = if kind == BARE_KIND { "" } else { kind };
        let path = dir.join(format!("item{ext}"));
        std::fs::File::create(&path).ok()?;
        Some(Self {
            path,
            background,
            made: true,
        })
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        if self.made {
            // One an extension still has open stays, empty, until the next one takes its place.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(learned: &Learned) -> Vec<&str> {
        learned.recent.iter().map(|w| w.kind.as_str()).collect()
    }

    /// #726: a host warms up with one item of each of the kinds last right-clicked, latest first:
    /// another item of a kind takes its place, and only a few are kept.
    #[test]
    fn a_host_warms_up_with_the_kinds_of_items_last_right_clicked() {
        let mut learned = Learned::new();
        assert!(learned.right_clicked(".zip", Path::new(r"C:\work\a.zip")));
        assert!(learned.right_clicked(FOLDER_KIND, Path::new(r"C:\work\src")));
        assert!(learned.right_clicked(BACKGROUND_KIND, Path::new(r"C:\work")));
        assert!(
            !learned.right_clicked(".zip", Path::new(r"C:\work\b.zip")),
            "the same kinds: nothing to write"
        );
        assert_eq!(kinds(&learned), [".zip", BACKGROUND_KIND, FOLDER_KIND]);
        assert_eq!(
            learned.recent[0].path.as_deref(),
            Some(Path::new(r"C:\work\b.zip"))
        );
        assert!(learned.right_clicked(".rs", Path::new(r"C:\work\c.rs")));
        assert_eq!(kinds(&learned), [".rs", ".zip", BACKGROUND_KIND]);
    }

    /// #726: a kind of item a host was given up on isn't warmed up with, until its menu was read a
    /// few times again.
    #[test]
    fn a_kind_given_up_on_is_left_out_until_it_is_fine_again() {
        let mut learned = Learned::new();
        learned.right_clicked(".psd", Path::new(r"C:\work\a.psd"));
        learned.right_clicked(BACKGROUND_KIND, Path::new(r"C:\work"));
        assert!(learned.gave_up_on(".psd"));
        assert!(!learned.gave_up_on(".psd"), "known");
        let without = [BACKGROUND_KIND, FOLDER_KIND, BARE_KIND];
        assert_eq!(warm(&learned, &[]), without);
        learned.read_well(".psd");
        learned.read_well(".psd");
        assert!(learned.gave_up_on(".psd"), "counted from the start");
        for _ in 0..FINE_AGAIN {
            assert_eq!(warm(&learned, &[]), without);
            assert!(learned.read_well(".psd"));
        }
        assert_eq!(warm(&learned, &[]), [BACKGROUND_KIND, ".psd", FOLDER_KIND]);
        assert!(!learned.read_well(".psd"), "nothing to note any more");
    }

    /// The kinds a host is told to warm up with, when the menus of `known` are known.
    fn warm(learned: &Learned, known: &[&str]) -> Vec<String> {
        let warmers = learned.to_warm_up_with(|kind| known.contains(&kind));
        warmers.into_iter().map(|w| w.kind).collect()
    }

    /// #2394: on a new computer a host warms up with a folder, its empty space and a file, one of
    /// them that hung left out. Where some kinds were right-clicked, those whose menus aren't known
    /// come before the others, and three are all there ever are.
    #[test]
    fn a_new_computer_warms_up_with_what_everybody_right_clicks() {
        let mut learned = Learned::new();
        assert_eq!(warm(&learned, &[]), COMMON_KINDS);
        learned.gave_up_on(FOLDER_KIND);
        assert_eq!(warm(&learned, &[]), [BACKGROUND_KIND, BARE_KIND]);

        let mut learned = Learned::new();
        learned.right_clicked(".zip", Path::new(r"C:\work\a.zip"));
        learned.right_clicked(FOLDER_KIND, Path::new(r"C:\work"));
        let known = [".zip", FOLDER_KIND, BACKGROUND_KIND];
        assert_eq!(warm(&learned, &known), [FOLDER_KIND, ".zip", BARE_KIND]);
        learned.right_clicked(".txt", Path::new(r"C:\work\a.txt"));
        assert_eq!(warm(&learned, &[]), [".txt", FOLDER_KIND, ".zip"]);
    }

    /// What is written down comes back at the next start, without a single path in it, and without
    /// the kinds while the folders visited aren't to be remembered. An extension that is a piece of
    /// a name stays out as well.
    #[test]
    fn kinds_come_back_from_the_file_and_paths_never_go_in() {
        let mut learned = Learned::new();
        learned.right_clicked(".for anna", Path::new(r"C:\secret\notes.for Anna"));
        learned.right_clicked(".zip", Path::new(r"C:\secret\a.zip"));
        learned.right_clicked(BACKGROUND_KIND, Path::new(r"C:\secret"));
        learned.slow.push("Slow tool".into());
        learned.gave_up_on(".psd");
        let text = to_text(&learned, true).unwrap();
        assert!(!text.contains("secret") && !text.contains("anna"), "{text}");

        let back = from_text(text.as_bytes()).unwrap();
        assert_eq!(kinds(&back), [BACKGROUND_KIND, ".zip"]);
        assert!(back.recent.iter().all(|w| w.path.is_none()));
        assert_eq!(back.slow, learned.slow);
        assert_eq!(back.stuck, learned.stuck);

        let private = from_text(to_text(&learned, false).unwrap().as_bytes()).unwrap();
        assert!(private.recent.is_empty() && private.stuck.is_empty());
        assert_eq!(private.slow, learned.slow);
    }

    /// What this start has learned already goes before what the file says.
    #[test]
    fn the_file_adds_to_what_is_known() {
        let mut learned = Learned::new();
        learned.right_clicked(".zip", Path::new(r"C:\work\a.zip"));
        let saved = r#"{"format":1,"kinds":[".txt",".zip","Drive",".rs"],"slow":[],"stuck":[]}"#;
        learned.add_saved(from_text(saved.as_bytes()).unwrap());
        assert_eq!(kinds(&learned), [".zip", ".txt", DRIVE_KIND]);
        assert!(learned.recent[0].path.is_some());
    }

    /// A damaged file, one of another format and one made by hand are nothing learned, not an
    /// error.
    #[test]
    fn a_file_that_cannot_be_used_is_ignored() {
        assert_eq!(from_text(b""), None);
        assert_eq!(from_text(b"{\"format\":1,\"kinds\":["), None);
        let newer = r#"{"format":2,"kinds":[".zip"],"slow":[],"stuck":[]}"#;
        assert_eq!(from_text(newer.as_bytes()), None);
        let odd = r#"{"format":1,"kinds":["..\\..\\x",".a/b",""],"slow":[],"stuck":[]}"#;
        assert_eq!(from_text(odd.as_bytes()), Some(Learned::new()));
    }

    /// With no item of a kind at hand (a fresh start, or the last one is gone), one stands in: an
    /// empty file of the type, gone again afterwards, the folder it would be in, or Arke's own
    /// program for a type that can be run.
    #[test]
    fn an_item_stands_in_for_a_kind() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("warm");
        let exe = root.path().join("arke.exe");
        let stand_in = |kind: &str, path: Option<PathBuf>| {
            let kind = kind.to_owned();
            StandIn::of(&Warmer { kind, path }, &exe, &dir)
        };

        let gone = stand_in(".zip", Some(root.path().join("gone.zip"))).unwrap();
        assert_eq!(gone.path, dir.join("item.zip"));
        assert!(gone.path.is_file() && !gone.background);
        let path = gone.path.clone();
        drop(gone);
        assert!(!path.exists(), "removed again");

        let own = root.path().join("own.zip");
        std::fs::write(&own, b"x").unwrap();
        drop(stand_in(".zip", Some(own.clone())).unwrap());
        assert!(own.exists(), "the user's own file is only read");

        let space = stand_in(BACKGROUND_KIND, None).unwrap();
        assert!(space.background && space.path == dir);
        let folder = stand_in(FOLDER_KIND, None).unwrap();
        assert!(!folder.background && folder.path == dir);
        assert_eq!(stand_in(".bat", None).unwrap().path, exe);
        let drive = stand_in(DRIVE_KIND, None).unwrap();
        assert!(drive.path.parent().is_none(), "{:?}", drive.path);
        assert!(stand_in(r".x\..\y", None).is_none());
    }
}
