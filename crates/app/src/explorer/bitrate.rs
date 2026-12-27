// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Details view's Bitrate column (#2171): a video's total bitrate or an audio file's encoding
//! bitrate ("4,500 kbps"), written as the preview's details write it. Off by default.
//!
//! The bitrate comes in the same media details as the length, so reading it in the background is
//! shared with the Length column (`explorer/reads.rs`): a file is read once for both. Files
//! without a bitrate, and files that can't be read, show an empty cell and come last in a sort,
//! whichever way it runs.

use std::collections::HashMap;
use std::sync::Arc;

use arke_core::Entry;
use gpui::SharedString;

use super::Explorer;
use super::reads::Reads;

impl Reads {
    /// The bitrates known, in bits per second by name, for a sort by Bitrate. A file with none is
    /// left out: the sort puts it last.
    pub(super) fn bitrates(&self) -> HashMap<Arc<str>, u64> {
        self.values()
            .filter(|(_, seen)| seen.bitrate > 0)
            .map(|(name, seen)| (Arc::clone(name), u64::from(seen.bitrate)))
            .collect()
    }
}

impl Explorer {
    /// The column's text for `entry`: its bitrate once read; empty for anything else.
    pub(super) fn bitrate_text(&self, entry: &Entry) -> SharedString {
        self.reads
            .of(entry)
            .map(|seen| seen.bitrate)
            .filter(|&rate| rate > 0)
            .map_or_else(
                || SharedString::from(""),
                |rate| arke_core::media_info::format_bitrate(rate).into(),
            )
    }
}
