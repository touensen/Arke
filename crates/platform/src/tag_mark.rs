// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a tagged item went that isn't at its place any more. Each system's own part, which also
//! keeps the tags with the item, is its module's `tag_mark`.

use std::path::PathBuf;

/// What the file system says of an item asked for by its number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whereabouts {
    /// It is there: at this path.
    At(PathBuf),
    /// It is in the Recycle Bin.
    Recycled,
    /// It is no more.
    Gone,
    /// Nobody can tell: its drive isn't plugged in, or doesn't find items by number.
    Unknown,
}

impl Whereabouts {
    /// Of an item found at `path`, which may be in a drive's Recycle Bin.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let in_bin = path
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"));
        if in_bin {
            Self::Recycled
        } else {
            Self::At(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_in_the_recycle_bin_is_told_apart() {
        let bin = PathBuf::from("c:/$RECYCLE.BIN/S-1-5-21/$RABC.txt");
        assert_eq!(Whereabouts::at(bin), Whereabouts::Recycled);
        let file = PathBuf::from("c:/docs/a.txt");
        assert_eq!(Whereabouts::at(file.clone()), Whereabouts::At(file));
    }
}
