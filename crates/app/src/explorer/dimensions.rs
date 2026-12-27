// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Details view's Dimensions column (#151): the width and height of a picture or a video
//! ("4000 × 3000"), as File Explorer's column shows them. Off by default.
//!
//! A picture's size comes from its header, a video's from the details the system has for it (a
//! video filmed upright has the size one sees); nothing is decoded. Reading in the background,
//! for the rows on screen and for a sort by the column, is shared with the Length column
//! (`explorer/reads.rs`). Anything else shows an empty cell, as do files that can't be read.
//!
//! Pictures and videos count by pixels (width times height) in a sort, together; everything else
//! counts as 0.

use std::collections::HashMap;
use std::sync::Arc;

use arke_core::Entry;
use gpui::SharedString;

use super::Explorer;
use super::reads::Reads;

impl Reads {
    /// Pixel counts of the pictures and videos known, by name, for a sort by Dimensions.
    pub(super) fn pixel_counts(&self) -> HashMap<Arc<str>, u64> {
        self.values()
            .map(|(name, seen)| {
                let (width, height) = seen.size;
                (Arc::clone(name), u64::from(width) * u64::from(height))
            })
            .collect()
    }
}

/// "4000 × 3000".
pub(super) fn dimensions_text((width, height): (u32, u32)) -> SharedString {
    format!("{width} \u{d7} {height}").into()
}

impl Explorer {
    /// The column's text for `entry`: its width and height once read; empty for anything else.
    pub(super) fn dimensions_text(&self, entry: &Entry) -> SharedString {
        self.reads
            .of(entry)
            .map(|seen| seen.size)
            .filter(|&(w, h)| w > 0 && h > 0)
            .map_or_else(|| SharedString::from(""), dimensions_text)
    }

    /// Tests: files asked for since the folder was opened.
    #[cfg(test)]
    pub(crate) fn dimension_reads_for_test(&self) -> usize {
        self.reads.asked()
    }
}
