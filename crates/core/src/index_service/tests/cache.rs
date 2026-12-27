// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the saved index files: using a fresh one, choosing between the two, refusing old ones.

use super::*;
use crate::index::Seen;
use crate::index_service::cache::{alt_path, save, usable_caches};

/// Passive mode (network location not opened yet): loads the saved results but never walks or
/// watches.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn passive_mode_only_reads_the_cache() {
    let (_, cache, _tmp) = temp_cache("passive");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\nas",
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    {
        let svc = IndexService::start(fs, opts(Some(cache.clone())), || {});
        wait("first build", || ready(&svc));
    }
    let fs = FakeFs::new();
    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        IndexOptions {
            passive: true,
            ..opts(Some(cache))
        },
        || {},
    );
    wait("cache loaded", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\nas\old-report.txt"]);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fs.read_dir_calls(), 0, "no walk");
    assert_eq!(fs.watcher_count(Path::new(r"C:\")), 0, "no watch");
    drop(svc);
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_fresh_cache_is_used_without_rescanning() {
    let tmp_dir = tempfile::tempdir().unwrap();
    let dir = tmp_dir.path().to_path_buf();
    let cache = dir.join("index.bin");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\old",
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    {
        let svc = IndexService::start(fs, opts(Some(cache.clone())), || {});
        wait("first build", || ready(&svc));
    }
    // Saved index still fresh: no rewalk (stale contents until a watch event or periodic
    // rebuild).
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\new",
        vec![Entry::new("new-report.txt", EntryKind::File, 1, None, 0)],
    );
    let mut options = opts(Some(cache.clone()));
    options.refresh_after = Duration::from_hours(24);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options, || {});
    wait("cache loaded", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\old\old-report.txt"]);
    assert_eq!(fs.read_dir_calls(), 0, "no walk");
    // Manual rebuild: the mapped file can't be overwritten, so write the alternate, switch,
    // delete the old.
    svc.rebuild();
    wait("rebuild done", || {
        found(&svc, "report") == [r"C:\new\new-report.txt"]
    });
    wait("switched to alt file", || {
        dir.join("index.alt.bin").exists() && !cache.exists()
    });
    drop(svc);
    // Next start loads the newer file.
    let mut options = opts(Some(cache));
    options.refresh_after = Duration::from_hours(24);
    let svc = IndexService::start(FakeFs::new(), options, || {});
    wait("new cache loaded", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\new\new-report.txt"]);
    drop(svc);
}

/// An index of `C:\old\old-report.txt`, and a newer one that also has `new-report.txt`.
fn older_and_newer() -> (Index, Index) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\old",
        vec![Entry::new("old-report.txt", EntryKind::File, 1, None, 0)],
    );
    let older = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 1,
        modified: 0,
    };
    let mut older = older;
    older.index_children();
    let older = Arc::new(older);
    let mut delta = Delta::new(Arc::clone(&older));
    delta.record(Path::new(r"C:\old\new-report.txt"), Some(&seen));
    let newer = older
        .merged(
            Some(&delta),
            None,
            &BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .index;
    drop(delta);
    let older = Arc::try_unwrap(older).expect("the delta was its only other holder");
    assert!(newer.built_at() > older.built_at());
    (older, newer)
}

fn start_fresh(cache: &Path) -> IndexService {
    let mut options = opts(Some(cache.to_path_buf()));
    options.refresh_after = Duration::from_hours(24);
    IndexService::start(FakeFs::new(), options, || {})
}

/// Black-tech #6: which saved file to load is decided from the headers alone, newest first
/// whatever its name; only that one is opened.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn loads_the_newer_saved_file_by_its_header() {
    let dir = std::env::temp_dir().join(format!("arke-index-newer-{}", std::process::id()));
    let cache = dir.join("index.bin");
    let (older, newer) = older_and_newer();
    // The newer one under the alternate name, so the order can't come from the names.
    save(&cache, &older).unwrap();
    save(&alt_path(&cache), &newer).unwrap();
    let (picked, missing) = usable_caches(&cache, |_| true);
    assert_eq!(picked, [alt_path(&cache), cache.clone()]);
    assert_eq!(missing, Rebuild::NoIndex);
    let (picked, missing) = usable_caches(&cache, |_| false);
    assert!(picked.is_empty());
    assert_eq!(missing, Rebuild::SettingsChanged);
    let (picked, missing) = usable_caches(&dir.join("none.bin"), |_| true);
    assert!(picked.is_empty());
    assert_eq!(missing, Rebuild::NoIndex);

    let svc = start_fresh(&cache);
    wait("newer loaded", || ready(&svc));
    let mut hits = found(&svc, "report");
    hits.sort();
    assert_eq!(hits, [r"C:\old\new-report.txt", r"C:\old\old-report.txt"]);
    assert!(!cache.exists(), "the older one is deleted");
    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A newer file that is damaged past its header: the older one is opened instead.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn falls_back_to_the_older_file_when_the_newer_is_damaged() {
    let dir = std::env::temp_dir().join(format!("arke-index-damaged-{}", std::process::id()));
    let cache = dir.join("index.bin");
    let (older, newer) = older_and_newer();
    save(&cache, &older).unwrap();
    let alt = alt_path(&cache);
    save(&alt, &newer).unwrap();
    // Break a name in the pool: the header still reads, validation fails.
    let mut bytes = std::fs::read(&alt).unwrap();
    let needle = b"new-report.txt";
    let at = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    bytes[at] = 0xFF;
    std::fs::write(&alt, &bytes).unwrap();
    assert!(Index::read_header(&alt).is_ok());
    assert_eq!(usable_caches(&cache, |_| true).0, [alt, cache.clone()]);

    let svc = start_fresh(&cache);
    wait("older loaded", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\old\old-report.txt"]);
    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file saved by a version with the previous format is rebuilt and replaced.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_index_saved_in_the_previous_format_is_rebuilt() {
    let dir = std::env::temp_dir().join(format!("arke-index-oldformat-{}", std::process::id()));
    let cache = dir.join("index.bin");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![Entry::new("report.txt", EntryKind::File, 1, None, 0)],
    );
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    save(&cache, &index).unwrap();
    let mut bytes = std::fs::read(&cache).unwrap();
    bytes[..8].copy_from_slice(b"ARKEIDX7");
    std::fs::write(&cache, &bytes).unwrap();
    let walked = fs.read_dir_calls();

    let mut options = opts(Some(cache.clone()));
    options.refresh_after = Duration::from_hours(24);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options, || {});
    wait("rebuilt", || ready(&svc));
    assert_eq!(svc.last_rebuild(), Some(Rebuild::Unreadable));
    assert!(fs.read_dir_calls() > walked, "walked again");
    assert_eq!(found(&svc, "report"), [r"C:\docs\report.txt"]);
    wait("saved in the current format", || {
        Index::read_header(&cache).is_ok()
    });
    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}
