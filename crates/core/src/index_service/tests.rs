// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the index service: shared helpers here, the tests by topic in the modules below.

use super::*;
use crate::entry::{Entry, EntryKind};
use crate::fake::FakeFs;
use crate::index_query::Clock;
use crate::journal::FakeJournal;

mod build;
mod cache;
mod changes;
mod checkpoint;
mod compare;
mod folders;
mod hot;
mod journal;
mod left_out;
mod open;
mod search;
mod set;

/// Records past which a test's (small) index is due for a merge ([`merge_policy::records_due`]).
const OVERLAY_MAX: usize = merge_policy::MERGE_FLOOR;
/// Records at once past which a test's index is rebuilt instead ([`merge_policy::burst_limit`]).
const BURST_MAX: usize = 2 * merge_policy::MERGE_FLOOR;

fn wait(what: &str, ok: impl Fn() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(5), "timeout: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn opts(cache: Option<PathBuf>) -> IndexOptions {
    IndexOptions {
        roots: vec![PathBuf::from(r"C:\")],
        drives: Vec::new(),
        cache,
        threads: 2,
        thread_init: Arc::new(|| {}),
        refresh_after: Duration::ZERO,
        journal: None,
        can_build: Arc::new(|| true),
        skip_build_dirs: false,
        passive: false,
        excluded: Vec::new(),
        defaults: crate::index::DefaultExclusions::default(),
        max_items: None,
        incremental: false,
        private_bytes: || None,
        searches: Arc::default(),
    }
}

fn found(svc: &IndexService, query: &str) -> Vec<String> {
    svc.search(query, Clock::default(), 10, false)
        .iter()
        .map(|h| h.path.display().to_string())
        .collect()
}

fn ready(svc: &IndexService) -> bool {
    let s = svc.status();
    s.count.is_some() && s.scanning.is_none()
}

fn share_opts(cache: Option<PathBuf>) -> IndexOptions {
    IndexOptions {
        roots: vec![PathBuf::from(r"\\nas\s")],
        incremental: true,
        refresh_after: Duration::from_hours(1),
        ..opts(cache)
    }
}

fn share_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let then = Some(std::time::UNIX_EPOCH + Duration::from_secs(1_000));
    fs.insert_dir(
        r"\\nas\s",
        vec![Entry::new("docs", EntryKind::Dir, 0, then, 0)],
    );
    fs.insert_dir(
        r"\\nas\s\docs",
        vec![Entry::new("plan.txt", EntryKind::File, 1, None, 0)],
    );
    fs
}

fn journal_opts(cache: &Path, journal: &Arc<FakeJournal>) -> IndexOptions {
    let mut o = opts(Some(cache.to_path_buf()));
    // With a journal the saved index's age doesn't matter.
    o.refresh_after = Duration::ZERO;
    o.journal = Some(Arc::clone(journal) as Arc<dyn Journal>);
    o
}

/// A folder of its own and the index file in it; the folder goes when the last is dropped.
fn temp_cache(tag: &str) -> (PathBuf, PathBuf, tempfile::TempDir) {
    let tmp = tempfile::Builder::new()
        .prefix(&format!("arke-journal-{tag}-"))
        .tempdir()
        .unwrap();
    let dir = tmp.path().to_path_buf();
    let cache = dir.join("index.bin");
    (dir, cache, tmp)
}
