//! Which drives are BitLocker drives that are locked now, for the lock on their icons (#623).
//!
//! The drive list never asks: telling a locked drive costs a few shell calls (`Shell::is_drive_locked`),
//! so it is asked here, on a thread of its own after the list is in, and only for the local drives
//! that couldn't say how full they are (a locked drive can't). The answer is kept for the icons to
//! read while they draw; a drive found locked by failing to open, or opened after unlocking, updates
//! it too.

use std::path::{Path, PathBuf};

use parking_lot::RwLock;

use crate::shell::{Place, PlaceKind};

/// The roots of the drives found locked.
static LOCKED: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Whether the drive at `root` was found locked. Cheap: for drawing.
pub(crate) fn is_locked(root: &Path) -> bool {
    let locked = LOCKED.read();
    !locked.is_empty() && locked.iter().any(|r| same_root(r, root))
}

/// The local drives among `places` that may be locked: those that gave no free space.
pub(crate) fn candidates(places: &[Place]) -> Vec<PathBuf> {
    places
        .iter()
        .filter(|p| {
            matches!(
                p.kind,
                PlaceKind::Drive {
                    remote: false,
                    space: None
                }
            )
        })
        .map(|p| p.path.clone())
        .collect()
}

/// Notes that `root` is locked (`true`) or not (`false`). Returns whether that changed anything.
pub(crate) fn set(root: &Path, locked: bool) -> bool {
    let mut all = LOCKED.write();
    let at = all.iter().position(|r| same_root(r, root));
    match (at, locked) {
        (None, true) => {
            all.push(root.to_path_buf());
            true
        }
        (Some(ix), false) => {
            all.remove(ix);
            true
        }
        _ => false,
    }
}

/// Drive roots compare ignoring case (`e:\` and `E:\`).
fn same_root(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(path: &str, remote: bool, space: Option<(u64, u64)>) -> Place {
        Place {
            label: path.to_owned(),
            path: PathBuf::from(path),
            kind: PlaceKind::Drive { remote, space },
        }
    }

    /// Only a local drive that gave no free space is asked: the others (and every other kind of
    /// place) cost no shell call.
    #[test]
    fn only_local_drives_without_space_are_candidates() {
        let places = [
            drive(r"C:\", false, Some((1, 2))),
            drive(r"E:\", false, None),
            drive(r"Z:\", true, None),
        ];
        assert_eq!(candidates(&places), [PathBuf::from(r"E:\")]);
    }

    /// A drive noted as locked reads as locked in any case, until it is noted as not.
    #[test]
    fn a_drive_stays_locked_until_noted_otherwise() {
        let root = Path::new(r"Q:\");
        assert!(!is_locked(root));
        assert!(set(root, true));
        assert!(!set(root, true), "already noted");
        assert!(is_locked(Path::new(r"q:\")));
        assert!(set(root, false));
        assert!(!is_locked(root));
        assert!(!set(root, false));
    }
}
