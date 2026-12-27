// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Recycle Bin items: telling them apart, deleting them for good, and removing what is left of
//! them in the bin once they are put back.

use std::path::{Path, PathBuf};

use crate::error::PlatformError;
use crate::types::OpOutcome;
use crate::windows::{fast_recycle, purge};

/// Whether `path` is a top-level Recycle Bin item: `X:/$Recycle.Bin/<SID>/$R...` on NTFS, or
/// `X:/$Recycle.Bin/$R...` on exFAT and FAT drives, whose bin has no folder per user (#330).
/// Neither the bin folders themselves nor anything nested inside an item matches.
pub(crate) fn in_recycle_bin(path: &Path) -> bool {
    use std::path::Component;
    let mut parts = path.components();
    let in_bin = matches!(parts.next(), Some(Component::Prefix(_)))
        && matches!(parts.next(), Some(Component::RootDir))
        && parts
            .next()
            .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"));
    if !in_bin {
        return false;
    }
    let rest: Vec<&str> = parts.filter_map(|c| c.as_os_str().to_str()).collect();
    let item = |name: &str| name.starts_with("$R") && name.len() > 2;
    match rest.as_slice() {
        [name] => item(name),
        [sid, name] => sid.starts_with("S-1-") && item(name),
        _ => false,
    }
}

/// Permanently deletes Recycle Bin items (Arke has already asked) with Arke's own walk, not
/// the copy engine: no Windows dialogs, progress and cancel through `progress`, per-item
/// failures reported while the rest continues (see [`purge::purge_bin`]). If any
/// item is outside the Recycle Bin, the whole batch is rejected and nothing is deleted.
/// Afterwards Explorer and the desktop's bin icon are told the bins changed.
pub fn purge_recycled(
    items: &[crate::types::RecycledItem],
    progress: &crate::types::OpProgress,
) -> Result<OpOutcome, PlatformError> {
    if let Some(stray) = items
        .iter()
        .find(|item| !in_recycle_bin(Path::new(&item.now)))
    {
        return Err(PlatformError::Missing {
            name: stray.now.clone(),
        });
    }
    let entries: Vec<purge::BinItem> = items
        .iter()
        .map(|item| purge::BinItem {
            data: PathBuf::from(&item.now),
            shown: item.from.join(&item.name),
        })
        .collect();
    let started = std::time::Instant::now();
    let result = purge::purge_bin(&entries, progress);
    super::perform::summarize(items.len(), started, progress, &result);
    let mut bins: Vec<&Path> = entries.iter().filter_map(|e| e.data.parent()).collect();
    bins.sort_unstable();
    bins.dedup();
    fast_recycle::notify_bins(&bins);
    result
}

/// After items leave the Recycle Bin, removes the matching `$I...` metadata files (paired
/// with `$R...`) so the bin doesn't keep empty entries. Touches only those `$I` files.
pub(super) fn forget_recycled<'a>(places: impl Iterator<Item = &'a str>) {
    for now in places {
        let now = Path::new(now);
        if !in_recycle_bin(now) {
            continue;
        }
        // `\\?\`: a name with a trailing period or space only exists that way, and must not
        // look gone when it is still there.
        let now = arke_core::path::verbatim(now);
        // Keep the metadata for items still in the bin (move or delete failed).
        if std::fs::symlink_metadata(&now).is_ok() {
            continue;
        }
        let Some(name) = now.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let info = now.with_file_name(format!("$I{}", &name[2..]));
        if info.is_file() {
            let _ = std::fs::remove_file(info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_items_directly_in_the_bin_count() {
        assert!(in_recycle_bin(Path::new(
            "C:/$Recycle.Bin/S-1-5-21-1/$RABC12.txt"
        )));
        assert!(in_recycle_bin(Path::new("d:/$RECYCLE.BIN/S-1-5-21-1/$R1")));
        // Contents of a recycled folder are not items themselves.
        assert!(!in_recycle_bin(Path::new(
            "C:/$Recycle.Bin/S-1-5-21-1/$RABC12/inner.txt"
        )));
        assert!(!in_recycle_bin(Path::new("C:/$Recycle.Bin/S-1-5-21-1")));
        assert!(!in_recycle_bin(Path::new("C:/$Recycle.Bin")));
        // $I files, a bare prefix, or same-named files elsewhere don't match.
        assert!(!in_recycle_bin(Path::new(
            "C:/$Recycle.Bin/S-1-5-21-1/$IABC12.txt"
        )));
        assert!(!in_recycle_bin(Path::new("C:/$Recycle.Bin/S-1-5-21-1/$R")));
        assert!(!in_recycle_bin(Path::new("C:/Users/me/$RABC12.txt")));
        assert!(!in_recycle_bin(Path::new("$Recycle.Bin/S-1/$RABC12.txt")));
        // #330: exFAT and FAT drives keep items right in the bin, with no folder per user.
        assert!(in_recycle_bin(Path::new(r"E:\$RECYCLE.BIN\$RU1O20G.txt")));
        assert!(!in_recycle_bin(Path::new(r"E:\$RECYCLE.BIN\$IU1O20G.txt")));
        assert!(!in_recycle_bin(Path::new(r"E:\$RECYCLE.BIN\desktop.ini")));
        assert!(!in_recycle_bin(Path::new(
            r"E:\$RECYCLE.BIN\$RABC\$RDEF.txt"
        )));
        assert!(!in_recycle_bin(Path::new(
            r"E:\$RECYCLE.BIN\$RABC\inner.txt"
        )));
    }
}
