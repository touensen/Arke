// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of roots that can't be listed (#1499): the rest is indexed, and nothing rebuilds over and
//! over because of them.

use std::io;

use super::*;
use crate::fs::WatchEvent;
use crate::index::RootFailure;
use crate::index_service::left_out::retry_wait;

/// `C:\work\report.txt`, and `S:\logs\report-log.txt` on a second drive.
fn two_drives() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(r"C:\work", vec![file("report.txt")]);
    fs.insert_dir(r"S:\logs", vec![file("report-log.txt")]);
    fs
}

fn start(fs: &Arc<FakeFs>, cache: Option<&Path>) -> IndexService {
    let options = IndexOptions {
        roots: vec![PathBuf::from(r"C:\"), PathBuf::from(r"S:\")],
        refresh_after: Duration::from_hours(1),
        ..opts(cache.map(Path::to_path_buf))
    };
    IndexService::start(Arc::clone(fs) as Arc<dyn Fs>, options, || {})
}

fn idle(svc: &IndexService) -> bool {
    !svc.shared.building.load(Ordering::Acquire)
}

/// A drive there is no permission to list: the other one is indexed and saved without it, the
/// next start takes that index as it is, and the drive is indexed once it can be read.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drive_without_permission_is_left_out_and_the_rest_saved() {
    let (_, cache, _tmp) = temp_cache("denied");
    let s = Path::new(r"S:\");
    let fs = two_drives();
    fs.fail(s, io::ErrorKind::PermissionDenied);
    {
        let svc = start(&fs, Some(&cache));
        wait("built without it", || ready(&svc));
        assert_eq!(found(&svc, "report"), [r"C:\work\report.txt"]);
        assert_eq!(svc.shared.root_failure(1), Some(RootFailure::Denied));
        assert!(
            svc.shared.watch_alive.load(Ordering::Acquire),
            "the other one is watched as usual"
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(svc.rebuilds(), 1, "not tried again by itself");
    }
    {
        let svc = start(&fs, Some(&cache));
        wait("loaded", || ready(&svc));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(svc.rebuilds(), 0, "no rebuild because of it");
        assert_eq!(found(&svc, "report"), [r"C:\work\report.txt"]);

        fs.stop_failing(s);
        svc.drives_changed();
        // Both drives, a folder in each and a file in each. (No search meanwhile: one could hold
        // on to the old file, which goes as the new index comes in.)
        wait("indexed now", || svc.status().count == Some(6));
        assert_eq!(found(&svc, "report-log"), [r"S:\logs\report-log.txt"]);
        assert_eq!(svc.last_rebuild(), Some(Rebuild::RootReadable));
        assert_eq!(fs.watcher_count(s), 1, "and watched");
    }
    let svc = start(&fs, Some(&cache));
    wait("loaded with both", || ready(&svc));
    assert_eq!(found(&svc, "report").len(), 2);
    assert_eq!(svc.rebuilds(), 0);
}

/// A drive left out of the saved index that can be read at the next start is indexed then.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drive_left_out_is_indexed_at_the_next_start() {
    let (_, cache, _tmp) = temp_cache("denied-start");
    let s = Path::new(r"S:\");
    let fs = two_drives();
    fs.fail(s, io::ErrorKind::PermissionDenied);
    {
        let svc = start(&fs, Some(&cache));
        wait("built without it", || ready(&svc));
    }
    fs.stop_failing(s);
    let svc = start(&fs, Some(&cache));
    wait("indexed now", || found(&svc, "report-log").len() == 1);
    assert_eq!(svc.last_rebuild(), Some(Rebuild::RootReadable));
}

/// A drive that is away during a rebuild keeps what the index had of it, changes seen since that
/// walk included, also after a restart; once it is back it is indexed again by itself.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drive_that_is_away_keeps_its_items() {
    let (_, cache, _tmp) = temp_cache("away");
    let (work, logs) = (Path::new(r"C:\work"), Path::new(r"S:\logs"));
    let s = Path::new(r"S:\");
    let fs = two_drives();
    {
        let svc = start(&fs, Some(&cache));
        wait("built", || ready(&svc));
        fs.add_file(logs, "second-log.txt", 1);
        fs.emit(s, &WatchEvent::Changed(vec![logs.join("second-log.txt")]));
        wait("change recorded", || found(&svc, "second-log").len() == 1);

        fs.fail(s, io::ErrorKind::NotConnected);
        fs.add_file(work, "new-report.txt", 1);
        svc.rebuild();
        wait("the other drive is rebuilt", || {
            ready(&svc) && found(&svc, "new-report").len() == 1
        });
        assert_eq!(svc.shared.root_failure(1), Some(RootFailure::Away));
        assert_eq!(found(&svc, "report-log"), [r"S:\logs\report-log.txt"]);
        assert_eq!(found(&svc, "second-log"), [r"S:\logs\second-log.txt"]);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(svc.rebuilds(), 2, "only looked at, not rebuilt");
        svc.save_changes();
    }
    let svc = start(&fs, Some(&cache));
    wait("loaded", || ready(&svc));
    assert_eq!(found(&svc, "report-log"), [r"S:\logs\report-log.txt"]);
    assert_eq!(found(&svc, "second-log"), [r"S:\logs\second-log.txt"]);
    assert_eq!(svc.rebuilds(), 0);

    fs.add_file(logs, "third-log.txt", 1);
    fs.stop_failing(s);
    wait("back", || found(&svc, "third-log").len() == 1);
    assert_eq!(svc.last_rebuild(), Some(Rebuild::RootReadable));
}

/// After a build that could list nothing, what asks for a rebuild by itself waits, longer after
/// each failure; one the user asks for doesn't.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn rebuilds_wait_after_one_that_failed() {
    let (c, s) = (Path::new(r"C:\"), Path::new(r"S:\"));
    let fs = two_drives();
    fs.fail(c, io::ErrorKind::NotConnected);
    fs.fail(s, io::ErrorKind::PermissionDenied);
    let svc = start(&fs, None);
    // The waits before: 50, 100, 200, 400 and 800 ms. The next one is 1.6 s.
    wait("failed a few times", || {
        svc.shared.left_out.lock().failures == 6 && idle(&svc)
    });
    let tried = svc.rebuilds();
    for i in 0..20 {
        let count = OVERLAY_MAX + i;
        svc.shared.request_build(Rebuild::OverlayFull(count));
        svc.shared.request_build(Rebuild::TooManyChanges(count));
        svc.shared.request_build(Rebuild::JournalGap);
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(svc.rebuilds(), tried, "they wait");
    assert_eq!(svc.status().count, None, "no empty index in its place");
    svc.rebuild();
    wait("asked for", || svc.rebuilds() == tried + 1 && idle(&svc));

    fs.stop_failing(c);
    svc.drives_changed();
    wait("built", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\work\report.txt"]);
}

#[test]
fn each_failure_doubles_the_wait_up_to_a_limit() {
    assert_eq!(retry_wait(1), ROOT_RETRY);
    assert_eq!(retry_wait(2), ROOT_RETRY * 2);
    assert_eq!(retry_wait(3), ROOT_RETRY * 4);
    assert_eq!(retry_wait(u32::MAX), ROOT_RETRY_MAX);
}

/// Only a missing permission leaves a drive out; anything else means it is away for now.
#[test]
fn only_access_denied_counts_as_denied() {
    let of = |kind: io::ErrorKind| RootFailure::of(&io::Error::from(kind));
    assert_eq!(of(io::ErrorKind::PermissionDenied), RootFailure::Denied);
    assert_eq!(of(io::ErrorKind::NotFound), RootFailure::Away);
    assert_eq!(of(io::ErrorKind::NotConnected), RootFailure::Away);
    #[cfg(windows)]
    {
        let code = |code: u32| RootFailure::of(&io::Error::from_raw_os_error(code.cast_signed()));
        // ERROR_ACCESS_DENIED, also as the HRESULT listings fail with.
        assert_eq!(code(5), RootFailure::Denied);
        assert_eq!(code(0x8007_0005), RootFailure::Denied);
        // ERROR_PATH_NOT_FOUND, ERROR_NOT_READY, ERROR_IO_DEVICE.
        assert_eq!(code(3), RootFailure::Away);
        assert_eq!(code(21), RootFailure::Away);
        assert_eq!(code(1117), RootFailure::Away);
    }
}
