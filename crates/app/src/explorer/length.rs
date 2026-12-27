// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Details view's Length column (#1497): how long a video or audio file plays ("3:07",
//! "1:02:45"), as File Explorer's Length column shows it. Off by default.
//!
//! The length comes from the same reader the preview's details use (the system's property system on
//! Windows, in the thumbnail host process; `ffprobe` on Linux) and its cache, so a file looked at
//! in the preview or read here once is not read again until it changes. Nothing is decoded. An
//! online-only cloud file is never asked (reading it would download it), nor is anything on a
//! server or a phone, as for the Dimensions column. Reading in the background, for the rows on
//! screen and for a sort by the column, is shared with it (`explorer/reads.rs`). Files without a
//! length, and files that can't be read, show an empty cell and come last in a sort, whichever way
//! it runs.

use std::collections::HashMap;
use std::sync::Arc;

use arke_core::Entry;
use gpui::SharedString;

use super::Explorer;
use super::reads::Reads;

impl Reads {
    /// The lengths known, in milliseconds by name, for a sort by Length. A file with none is left
    /// out: the sort puts it last.
    pub(super) fn millis(&self) -> HashMap<Arc<str>, u64> {
        self.values()
            .filter(|(_, seen)| seen.millis > 0)
            .map(|(name, seen)| (Arc::clone(name), seen.millis))
            .collect()
    }
}

impl Explorer {
    /// The column's text for `entry`: its length once read; empty for anything else.
    pub(super) fn length_text(&self, entry: &Entry) -> SharedString {
        self.reads
            .of(entry)
            .map(|seen| seen.millis)
            .filter(|&ms| ms > 0)
            .map_or_else(
                || SharedString::from(""),
                |ms| arke_core::media_info::format_duration(ms).into(),
            )
    }

    /// Tests: files asked for since the folder was opened.
    #[cfg(test)]
    pub(crate) fn length_reads_for_test(&self) -> usize {
        self.reads.asked()
    }
}
