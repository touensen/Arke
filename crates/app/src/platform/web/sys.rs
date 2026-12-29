// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A browser's answers to the system queries (`platform/sys.rs`). The glob takes
//! `unported/sys.rs`'s stand-ins for the rest, which the names here shadow.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) use super::super::unported::sys::*;

/// The language the page is in.
pub(crate) fn ui_locale() -> String {
    crate::web::locale()
}

/// What is behind the window in the page shows through its frame, as Mica does.
pub(crate) const fn supports_mica() -> bool {
    true
}

/// The time, and how far the page's clock is ahead of UTC.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        });
    arke_core::index_query::Clock {
        now,
        utc_offset: crate::web::utc_offset(),
    }
}

/// A page has the one disk.
pub(crate) fn mount_points() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

/// The mount point `path` is on: every file is on the one disk.
pub(crate) fn mount_point_of(_path: &Path) -> Option<PathBuf> {
    mount_points().pop()
}
