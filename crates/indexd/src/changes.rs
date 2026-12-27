// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Journal records to paths. A record only carries the parent folder's FRN and a name, so the
//! parent's current path has to be looked up.
//!
//! Also filters out other people's data: changes inside other users' profiles
//! (`C:\Users\<other>`) are not sent.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use arke_core::journal::Change;

use crate::usn::{
    INTERESTING, REASON_FILE_DELETE, REASON_RENAME_NEW_NAME, REASON_RENAME_OLD_NAME, Record,
};

/// Folder FRN to its current path.
pub(crate) trait Resolve {
    fn dir_path(&mut self, frn: u128) -> Option<PathBuf>;
    /// Folder `frn` was deleted. NTFS only deletes empty folders, so nothing looked up below it
    /// is affected, and its FRN won't come back (FRNs carry a sequence number).
    fn forget_deleted(&mut self, frn: u128);
    /// Folder `frn` was renamed or moved away from `old`, so lookups at or below `old` may be
    /// stale. `None` when its old path isn't known: any lookup may be.
    fn forget_moved(&mut self, frn: u128, old: Option<&Path>);
}

/// Cached lookup. A folder rename drops what was cached at or below its old path, a folder
/// delete only that folder: a miss costs opening the folder by ID, and clearing everything on
/// every such change made deleting a large tree look up each parent again.
pub(crate) struct Cached<F> {
    lookup: F,
    cache: HashMap<u128, Option<PathBuf>>,
}

const CACHE_MAX: usize = 50_000;

impl<F: FnMut(u128) -> Option<PathBuf>> Cached<F> {
    pub(crate) fn new(lookup: F) -> Self {
        Self {
            lookup,
            cache: HashMap::new(),
        }
    }
}

impl<F: FnMut(u128) -> Option<PathBuf>> Resolve for Cached<F> {
    fn dir_path(&mut self, frn: u128) -> Option<PathBuf> {
        if let Some(hit) = self.cache.get(&frn) {
            return hit.clone();
        }
        if self.cache.len() >= CACHE_MAX {
            self.cache.clear();
        }
        let path = (self.lookup)(frn);
        self.cache.insert(frn, path.clone());
        path
    }

    fn forget_deleted(&mut self, frn: u128) {
        self.cache.remove(&frn);
    }

    fn forget_moved(&mut self, frn: u128, old: Option<&Path>) {
        let Some(old) = old else {
            self.cache.clear();
            return;
        };
        self.cache.remove(&frn);
        // Failed lookups go too, as the full clear did: they are rare, and keeping one that a
        // rename made wrong would drop that folder's changes.
        self.cache
            .retain(|_, path| path.as_ref().is_some_and(|p| !p.starts_with(old)));
    }
}

/// Limits what is sent to what the connected user may see.
pub(crate) struct Privacy {
    /// Where all profiles live (`C:\Users`).
    pub(crate) profiles: Option<PathBuf>,
    /// The connected user's own profile.
    pub(crate) mine: Option<PathBuf>,
    /// Everything: only for the console probes an administrator runs (`cli.rs`), never a client.
    pub(crate) everything: bool,
}

impl Privacy {
    /// Compared by [`arke_core::path::key`], not by `Path::strip_prefix`: that one is
    /// case-sensitive and takes `C:/Users` and `\\?\C:\Users` for other folders, so a change
    /// reported under another spelling of a profile would get through. When where profiles live
    /// isn't known, only the user's own profile is (none when that isn't known either).
    pub(crate) fn allows(&self, path: &Path) -> bool {
        use arke_core::path::{key, key_within};
        use std::path::MAIN_SEPARATOR;
        if self.everything {
            return true;
        }
        let Some(profiles) = &self.profiles else {
            return self
                .mine
                .as_ref()
                .is_some_and(|mine| key_within(&key(path), &key(mine)));
        };
        let (path, profiles_key) = (key(path), key(profiles));
        if !key_within(&path, &profiles_key) {
            return true;
        }
        let Some(rest) = path.strip_prefix(profiles_key.as_str()) else {
            return true;
        };
        let mut parts = rest
            .trim_start_matches(MAIN_SEPARATOR)
            .split(MAIN_SEPARATOR)
            .filter(|part| !part.is_empty());
        let Some(owner) = parts.next() else {
            return true;
        };
        // `C:\Users\Bob` itself (the folder name) is fine; anything inside is not.
        if parts.next().is_none() {
            return true;
        }
        if owner.eq_ignore_ascii_case("public") {
            return true;
        }
        self.mine.as_ref().is_some_and(|mine| {
            key_within(&path, &key(mine)) && mine.parent().is_some_and(|p| key(p) == profiles_key)
        })
    }
}

/// A batch of records to deduplicated changed paths. With `renames` (the client takes them,
/// [`crate::proto::Agreed::renames`]) a folder's rename, the record of its old name and the one
/// of its new name (the same FRN, written one after the other), goes as one change with both
/// paths ([`Change::renamed`]), so Arke moves what it has instead of listing the folder again.
/// When only one side is one the client may see (moved out of or into another user's profile,
/// into the recycle bin), or the batch ends between the two, the two paths go as plain changes,
/// as without `renames`.
pub(crate) fn to_changes(
    records: &[Record],
    resolve: &mut impl Resolve,
    privacy: &Privacy,
    renames: bool,
) -> Vec<Change> {
    let mut out: Vec<Change> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    // Folders whose old name came and whose new one hasn't yet, by FRN: their old path.
    let mut pending: HashMap<u128, PathBuf> = HashMap::new();
    let mut push = |out: &mut Vec<Change>, change: Change| {
        if change.renamed_from.is_none()
            && let Some(&i) = index.get(&change.path)
        {
            out[i].moved_in |= change.moved_in;
            return;
        }
        // A rename always goes as it is: merged into an earlier change of its new path, its old
        // path would be lost. Later changes of that path merge into it.
        index.insert(change.path.clone(), out.len());
        out.push(change);
    };
    for rec in records {
        if rec.reason & INTERESTING == 0 {
            continue;
        }
        let path = resolve
            .dir_path(rec.parent)
            .map(|parent| parent.join(&rec.name));
        if rec.is_dir() && rec.reason & REASON_RENAME_OLD_NAME != 0 {
            resolve.forget_moved(rec.frn, path.as_deref());
        }
        if rec.is_dir() && rec.reason & REASON_FILE_DELETE != 0 {
            resolve.forget_deleted(rec.frn);
        }
        let Some(path) = path else {
            continue;
        };
        let moved_in = rec.is_dir() && rec.reason & REASON_RENAME_NEW_NAME != 0;
        let visible = privacy.allows(&path) && !inside_skipped(&path);
        if renames && rec.is_dir() {
            if rec.reason & REASON_RENAME_OLD_NAME != 0 && visible {
                // Held for the record of the new name.
                pending.insert(rec.frn, path);
                continue;
            }
            if moved_in && let Some(from) = pending.remove(&rec.frn) {
                if visible {
                    push(&mut out, Change::renamed(from, path));
                } else {
                    // Gone where the client can't follow: only the old place goes.
                    push(&mut out, Change::at(from, false));
                }
                continue;
            }
        }
        if !visible {
            continue;
        }
        push(&mut out, Change::at(path, moved_in));
    }
    // A rename whose new name is in the next batch: its old place goes now, and the new one is
    // listed when it comes, as without pairing.
    for (_, from) in pending {
        push(&mut out, Change::at(from, false));
    }
    out
}

/// Whether `path` is inside a folder the listing doesn't go into
/// ([`arke_core::index::is_skipped_dir`]: the recycle bin, restore data and such); such a folder
/// itself is listed, so a change to it is sent.
fn inside_skipped(path: &Path) -> bool {
    let mut parts = path.components();
    parts.next_back();
    parts.any(|part| {
        matches!(part, std::path::Component::Normal(_))
            && arke_core::index::is_skipped_dir(&part.as_os_str().to_string_lossy().to_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usn::{ATTRIBUTE_DIRECTORY, REASON_DATA_EXTEND, REASON_FILE_CREATE};
    use std::ffi::OsString;

    fn rec(frn: u128, parent: u128, reason: u32, dir: bool, name: &str) -> Record {
        Record {
            frn,
            parent,
            usn: 0,
            reason,
            attributes: if dir { ATTRIBUTE_DIRECTORY } else { 0x20 },
            name: OsString::from(name),
        }
    }

    fn privacy() -> Privacy {
        Privacy {
            profiles: Some(PathBuf::from(r"C:\Users")),
            mine: Some(PathBuf::from(r"C:\Users\Me")),
            everything: false,
        }
    }

    #[test]
    fn resolves_dedupes_and_marks_moved_folders() {
        let dirs: HashMap<u128, PathBuf> = [
            (5, PathBuf::from(r"C:\Users\Me\Docs")),
            (6, PathBuf::from(r"C:\")),
        ]
        .into();
        let mut lookups = 0;
        let mut resolve = Cached::new(|frn| {
            lookups += 1;
            dirs.get(&frn).cloned()
        });
        let records = [
            rec(10, 5, REASON_FILE_CREATE, false, "a.txt"),
            rec(10, 5, REASON_DATA_EXTEND, false, "a.txt"),
            // Permission-only change: ignored.
            rec(11, 5, 0x800, false, "secret.txt"),
            // Parent not found (already deleted): skipped.
            rec(12, 99, REASON_FILE_CREATE, false, "gone.txt"),
            rec(13, 6, REASON_RENAME_NEW_NAME, true, "Moved"),
            rec(14, 6, REASON_RENAME_NEW_NAME, false, "file-rename.txt"),
        ];
        let changes = to_changes(&records, &mut resolve, &privacy(), false);
        assert_eq!(
            changes,
            [
                Change::at(r"C:\Users\Me\Docs\a.txt", false),
                Change::at(r"C:\Moved", true),
                Change::at(r"C:\file-rename.txt", false),
            ]
        );
        drop(resolve);
        assert_eq!(lookups, 3, "each folder is looked up once");
    }

    /// For a client that takes them, a folder's rename goes as one change with both paths; a
    /// file's, one whose other side the client can't see, and one cut by the end of the batch go
    /// as plain changes, and a client that doesn't take them gets those for all.
    #[test]
    fn a_folder_rename_goes_as_one_change_with_both_paths() {
        let dirs: HashMap<u128, PathBuf> = [
            (5, PathBuf::from(r"C:\Users\Me\Docs")),
            (6, PathBuf::from(r"C:\Users\Me")),
            (7, PathBuf::from(r"C:\Users\Bob")),
            (8, PathBuf::from(r"C:\$Recycle.Bin")),
        ]
        .into();
        let records = [
            // Docs\Old -> Me\New.
            rec(20, 5, REASON_RENAME_OLD_NAME, true, "Old"),
            rec(20, 6, REASON_RENAME_NEW_NAME, true, "New"),
            // A file: two plain changes.
            rec(21, 5, REASON_RENAME_OLD_NAME, false, "a.txt"),
            rec(21, 5, REASON_RENAME_NEW_NAME, false, "b.txt"),
            // Into the recycle bin: only the old place goes.
            rec(22, 6, REASON_RENAME_OLD_NAME, true, "Trash me"),
            rec(22, 8, REASON_RENAME_NEW_NAME, true, "$R123"),
            // Out of another user's profile: listed where it is now.
            rec(23, 7, REASON_RENAME_OLD_NAME, true, "Shared"),
            rec(23, 6, REASON_RENAME_NEW_NAME, true, "Shared"),
            // Its new name comes in the next batch.
            rec(24, 6, REASON_RENAME_OLD_NAME, true, "Half"),
        ];
        let mut resolve = Cached::new(|frn| dirs.get(&frn).cloned());
        let changes = to_changes(&records, &mut resolve, &privacy(), true);
        assert_eq!(
            changes,
            [
                Change::renamed(r"C:\Users\Me\Docs\Old", r"C:\Users\Me\New"),
                Change::at(r"C:\Users\Me\Docs\a.txt", false),
                Change::at(r"C:\Users\Me\Docs\b.txt", false),
                Change::at(r"C:\Users\Me\Trash me", false),
                Change::at(r"C:\Users\Me\Shared", true),
                Change::at(r"C:\Users\Me\Half", false),
            ]
        );
        let mut resolve = Cached::new(|frn| dirs.get(&frn).cloned());
        let plain = to_changes(&records[..2], &mut resolve, &privacy(), false);
        assert_eq!(
            plain,
            [
                Change::at(r"C:\Users\Me\Docs\Old", false),
                Change::at(r"C:\Users\Me\New", true),
            ]
        );
    }

    #[test]
    fn forgets_paths_after_a_folder_is_renamed() {
        #[derive(Default)]
        struct Recording {
            deleted: Vec<u128>,
            moved: Vec<(u128, Option<PathBuf>)>,
        }
        impl Resolve for Recording {
            fn dir_path(&mut self, frn: u128) -> Option<PathBuf> {
                (frn == 2).then(|| PathBuf::from(r"C:\x"))
            }
            fn forget_deleted(&mut self, frn: u128) {
                self.deleted.push(frn);
            }
            fn forget_moved(&mut self, frn: u128, old: Option<&Path>) {
                self.moved.push((frn, old.map(Path::to_path_buf)));
            }
        }
        let mut resolve = Recording::default();
        let records = [
            rec(1, 2, REASON_RENAME_OLD_NAME, true, "old"),
            rec(3, 2, REASON_FILE_DELETE, false, "file"),
            rec(4, 2, REASON_FILE_DELETE, true, "dir"),
            rec(5, 2, REASON_RENAME_OLD_NAME, false, "file-rename.txt"),
            // Parent not found: the old path is unknown.
            rec(6, 99, REASON_RENAME_OLD_NAME, true, "lost"),
        ];
        to_changes(&records, &mut resolve, &privacy(), false);
        assert_eq!(
            resolve.deleted,
            [4],
            "only folder deletes forget the folder"
        );
        assert_eq!(
            resolve.moved,
            [(1, Some(PathBuf::from(r"C:\x\old"))), (6, None)],
            "only folder renames forget what was below them"
        );
    }

    #[test]
    fn a_rename_forgets_only_paths_below_the_old_place() {
        let dirs: HashMap<u128, PathBuf> = [
            (1, PathBuf::from(r"C:\a")),
            (2, PathBuf::from(r"C:\a\b")),
            (3, PathBuf::from(r"C:\ab")),
            (4, PathBuf::from(r"C:\c")),
        ]
        .into();
        let mut lookups: Vec<u128> = Vec::new();
        let mut resolve = Cached::new(|frn| {
            lookups.push(frn);
            dirs.get(&frn).cloned()
        });
        for frn in [1, 2, 3, 4, 9] {
            resolve.dir_path(frn);
        }
        resolve.forget_moved(1, Some(Path::new(r"C:\a")));
        resolve.forget_deleted(4);
        for frn in [1, 2, 3, 4, 9] {
            resolve.dir_path(frn);
        }
        resolve.forget_moved(3, None);
        resolve.dir_path(3);
        drop(resolve);
        // 3 (C:\ab) only shares a string prefix with C:\a and stays cached; 9 failed and is
        // tried again after a rename; an unknown old path forgets everything.
        assert_eq!(lookups, [1, 2, 3, 4, 9, 1, 2, 4, 9, 3]);
    }

    #[test]
    fn hides_other_peoples_profiles() {
        let p = privacy();
        assert!(p.allows(Path::new(r"C:\Users\Me\Desktop\a.txt")));
        assert!(
            p.allows(Path::new(r"C:\Users\me\Desktop\a.txt")),
            "case-insensitive"
        );
        assert!(p.allows(Path::new(r"C:\Users\Public\Music\x.mp3")));
        assert!(
            p.allows(Path::new(r"C:\Users\Bob")),
            "the profile folder itself is allowed"
        );
        assert!(!p.allows(Path::new(r"C:\Users\Bob\Desktop\diary.txt")));
        assert!(p.allows(Path::new(r"C:\Windows\notepad.exe")));
        assert!(
            p.allows(Path::new(r"D:\Users\Bob\x")),
            "other drives hold no profiles"
        );
        let nobody = Privacy {
            profiles: Some(PathBuf::from(r"C:\Users")),
            mine: None,
            everything: false,
        };
        assert!(
            !nobody.allows(Path::new(r"C:\Users\Me\a.txt")),
            "unknown user sees no profiles"
        );
    }

    /// Not knowing where profiles live, only the user's own one is told about; not knowing the
    /// user either, nothing.
    #[test]
    fn without_the_profiles_folder_only_ones_own_profile_is_shown() {
        let mine_only = Privacy {
            profiles: None,
            mine: Some(PathBuf::from(r"C:\Users\Me")),
            everything: false,
        };
        assert!(mine_only.allows(Path::new(r"C:\Users\Me\Desktop\a.txt")));
        assert!(!mine_only.allows(Path::new(r"C:\Users\Bob\Desktop\diary.txt")));
        assert!(!mine_only.allows(Path::new(r"C:\Windows\notepad.exe")));
        let nobody = Privacy {
            profiles: None,
            mine: None,
            everything: false,
        };
        assert!(!nobody.allows(Path::new(r"C:\Users\Bob\Desktop\diary.txt")));
        assert!(!nobody.allows(Path::new(r"C:\Windows\notepad.exe")));
    }

    /// Nothing inside the folders the listing skips is sent, whoever's it is; the folders
    /// themselves are.
    #[test]
    fn changes_inside_skipped_folders_are_not_sent() {
        let dirs: HashMap<u128, PathBuf> = [
            (5, PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1002")),
            (6, PathBuf::from(r"C:\System Volume Information")),
            (7, PathBuf::from(r"C:\")),
            (8, PathBuf::from(r"C:\$RECYCLE.BIN")),
        ]
        .into();
        let mut resolve = Cached::new(|frn| dirs.get(&frn).cloned());
        let records = [
            rec(10, 5, REASON_FILE_CREATE, false, "$RABC123.docx"),
            rec(11, 6, REASON_FILE_CREATE, false, "tracking.log"),
            rec(12, 8, REASON_FILE_CREATE, true, "S-1-5-21-1-2-3-1001"),
            rec(13, 7, REASON_FILE_CREATE, true, "$Recycle.Bin"),
            rec(14, 7, REASON_FILE_CREATE, false, "kept.txt"),
        ];
        let changes = to_changes(&records, &mut resolve, &privacy(), true);
        let paths: Vec<&Path> = changes.iter().map(|c| c.path.as_path()).collect();
        assert_eq!(
            paths,
            [Path::new(r"C:\$Recycle.Bin"), Path::new(r"C:\kept.txt")]
        );
    }

    /// Another spelling of a profile (letter case, `/`, `\\?\`) is still that profile, and a
    /// folder that only shares the start of its name is not.
    #[cfg(windows)]
    #[test]
    fn hides_other_profiles_however_they_are_spelled() {
        let p = Privacy {
            profiles: Some(PathBuf::from(r"C:\Users")),
            mine: Some(PathBuf::from(r"C:\Users\a")),
            everything: false,
        };
        for (path, allowed) in [
            (r"C:\Users\a\Desktop\x.txt", true),
            (r"c:\USERS\A\x.txt", true),
            ("C:/Users/a/x.txt", true),
            (r"\\?\C:\Users\a\x.txt", true),
            (r"C:\Users\Bob\diary.txt", false),
            (r"c:\users\BOB\diary.txt", false),
            ("C:/Users/Bob/diary.txt", false),
            (r"\\?\C:\Users\Bob\diary.txt", false),
            (r"\\?\c:\USERS\bob\diary.txt", false),
            (r"C:\Users\ab\diary.txt", false),
            ("C:/Users/ab/diary.txt", false),
            (r"C:\Users\Bob\", true),
            (r"C:\Users\PUBLIC\x.mp3", true),
            (r"C:\Users2\Bob\x.txt", true),
            (r"C:\Users", true),
        ] {
            assert_eq!(p.allows(Path::new(path)), allowed, "{path}");
        }
    }
}
