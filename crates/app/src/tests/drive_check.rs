// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: drives that go away without a notice (#1782), as one a program mounted and
//! unmounts itself. What Home and the sidebar list, and the tabs on the drive, follow.

use super::*;

/// `GetDriveTypeW`'s number for a fixed drive.
const FIXED: u32 = 3;

fn home_folder() -> PathBuf {
    std::env::var_os("USERPROFILE").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from)
}

/// The drives there are, as Windows would list them now.
fn set_drives(shell: &FakeShell, letters: &[char]) {
    *shell.extra_places.lock() = letters
        .iter()
        .map(|letter| Place {
            label: format!("Local Disk ({letter}:)"),
            path: PathBuf::from(format!("{letter}:\\")),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        })
        .collect();
    let drives = letters
        .iter()
        .map(|letter| (PathBuf::from(format!("{letter}:\\")), FIXED));
    *shell.drives.lock() = Some(drives.collect());
}

/// Comes back to Arke from another program, well after the last time, and lets a look at the
/// drives that starts then end.
fn come_back(cx: &mut VisualTestContext, shell: &FakeShell) {
    cx.deactivate_window();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let before = shell.drives_read.load(Ordering::SeqCst);
    cx.update(|window, _| window.activate_window());
    // Not asserted: what follows from it is what the tests look at.
    let deadline = Instant::now() + Duration::from_secs(2);
    while shell.drives_read.load(Ordering::SeqCst) == before && Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
}

fn lists(drive: &'static str) -> impl Fn(&Explorer) -> bool {
    move |v| v.places.iter().any(|p| p.path == Path::new(drive))
}

/// A window on `start` that lists C: and Z:, and has been come back to.
fn window_with_z<'a>(
    cx: &'a mut TestAppContext,
    start: &str,
) -> (
    Arc<FakeShell>,
    Entity<Workspace>,
    Entity<Explorer>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(start, vec![file("a.txt", 1)]);
    fs.insert_dir(home_folder(), vec![file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    set_drives(&shell, &['C', 'Z']);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), start);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(start));
    wait_until(cx, &view, "the drives", lists(r"Z:\"));
    come_back(cx, &shell);
    (shell, ws, view, cx)
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_gone_without_a_notice_leaves_with_its_tabs_on_coming_back(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"Z:\films");
    set_drives(&shell, &['C']);
    come_back(cx, &shell);
    wait_until(cx, &view, "Z: no longer listed", |v| !lists(r"Z:\")(v));
    assert!(view.update(cx, |v, _| lists(r"C:\")(v)), "C: stays");
    let home = home_folder().to_string_lossy().into_owned();
    wait_until(cx, &view, "its tab is off the drive", loaded(&home));
}

/// #1972: a mapped drive that is disconnected but still remembered stays in the lists; the tabs on
/// it leave, as there is nothing to read there.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_mapped_drive_that_is_disconnected_stays_listed_without_its_tabs(cx: &mut TestAppContext) {
    /// `GetDriveTypeW`'s numbers for a network drive and for a letter with no root.
    const REMOTE: u32 = 4;
    const NO_ROOT: u32 = 1;
    let set_z = |shell: &FakeShell, kind: u32| {
        *shell.drives.lock() = Some(vec![
            (PathBuf::from(r"C:\"), FIXED),
            (PathBuf::from(r"Z:\"), kind),
        ]);
    };
    let (shell, _ws, view, cx) = window_with_z(cx, r"Z:\films");
    set_z(&shell, REMOTE);
    come_back(cx, &shell);
    assert!(view.update(cx, |v, _| loaded(r"Z:\films")(v)), "tab stays");
    set_z(&shell, NO_ROOT);
    come_back(cx, &shell);
    let home = home_folder().to_string_lossy().into_owned();
    wait_until(cx, &view, "its tab is off the drive", loaded(&home));
    assert!(view.update(cx, |v, _| lists(r"Z:\")(v)), "Z: stays listed");
}

/// A drive that can't be read now (slow, or its server is away) still has its letter: it and its
/// tabs stay.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_that_only_fails_to_answer_stays(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"Z:\films");
    // Not listed by anything that reads it; the letter is still there.
    shell
        .extra_places
        .lock()
        .retain(|p| p.path != Path::new(r"Z:\"));
    let read = shell.drives_read.load(Ordering::SeqCst);
    come_back(cx, &shell);
    assert!(shell.drives_read.load(Ordering::SeqCst) > read, "looked");
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| lists(r"Z:\")(v)),
        "nothing changed, so nothing was read again"
    );
    assert!(view.update(cx, |v, _| loaded(r"Z:\films")(v)));
}

/// A drive is taken for gone only when it was in the list read before and a list read now lacks
/// it: a list that comes back empty (Windows couldn't say), or none at all, takes nothing away.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_list_of_drives_that_cant_be_read_takes_nothing_away(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"Z:\films");
    for unreadable in [Some(Vec::new()), None] {
        *shell.drives.lock() = unreadable;
        let read = shell.drives_read.load(Ordering::SeqCst);
        come_back(cx, &shell);
        assert!(shell.drives_read.load(Ordering::SeqCst) > read, "looked");
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(view.update(cx, |v, _| loaded(r"Z:\films")(v)), "tab stays");
    }
    // Readable again, the drives are compared with the last list that could be read.
    set_drives(&shell, &['C', 'Z']);
    come_back(cx, &shell);
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| loaded(r"Z:\films")(v)), "tab stays");
}

/// A folder deleted by another program on a drive that is there goes up to the nearest folder
/// left, as before: the drive check has no part in it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_folder_deleted_on_a_drive_that_is_there_goes_up(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"Z:\t", vec![dir("a")]);
    fs.insert_dir(r"Z:\t\a", vec![dir("b")]);
    fs.insert_many(r"Z:\t\a\b", 1);
    let shell = Arc::new(FakeShell::default());
    set_drives(&shell, &['C', 'Z']);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"Z:\t\a\b");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"Z:\t\a\b"));
    come_back(cx, &shell);
    let read = shell.drives_read.load(Ordering::SeqCst);
    fs.remove_dir(Path::new(r"Z:\t\a"));
    fs.emit(Path::new(r"Z:\t\a\b"), &arke_core::fs::WatchEvent::Rescan);
    wait_until(cx, &view, "up to Z:\\t", loaded(r"Z:\t"));
    assert!(view.update(cx, |v, _| lists(r"Z:\")(v)), "Z: stays");
    assert_eq!(
        shell.drives_read.load(Ordering::SeqCst),
        read,
        "the drives weren't read for it"
    );
}

/// Asked for again and again, the drives are read once more a second later, not each time.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_drives_are_read_at_most_once_a_second(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"C:\t");
    let dynamic: Arc<dyn Shell> = Arc::<FakeShell>::clone(&shell);
    let wait_for = |cx: &mut VisualTestContext, reads: usize| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while shell.drives_read.load(Ordering::SeqCst) < reads {
            cx.run_until_parked();
            assert!(Instant::now() < deadline, "not read for the time {reads}");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Its answer.
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
    };
    // One still wanted from opening the window runs first.
    for _ in 0..2 {
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
    }
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let before = shell.drives_read.load(Ordering::SeqCst);
    for _ in 0..20 {
        cx.update(|_, cx| crate::drive_check::check(&dynamic, cx));
    }
    wait_for(cx, before + 1);
    for _ in 0..20 {
        cx.update(|_, cx| crate::drive_check::check(&dynamic, cx));
    }
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(shell.drives_read.load(Ordering::SeqCst), before + 1);

    // The one that waited sees what happened meanwhile.
    set_drives(&shell, &['C']);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait_for(cx, before + 2);
    wait_until(cx, &view, "Z: no longer listed", |v| !lists(r"Z:\")(v));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(
        shell.drives_read.load(Ordering::SeqCst),
        before + 2,
        "and no more after it"
    );
}

/// An image another program ejects says only that it is being dismounted; its letter goes a
/// moment later.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_dismounted_drive_is_looked_for_once_its_letter_had_time_to_go(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"C:\t");
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let dynamic: Arc<dyn Shell> = Arc::<FakeShell>::clone(&shell);
    cx.update(|_, cx| crate::drive_check::dismounted(&dynamic, cx));
    cx.run_until_parked();
    set_drives(&shell, &['C']);
    cx.executor().advance_clock(Duration::from_secs(2));
    wait_until(cx, &view, "Z: no longer listed", |v| !lists(r"Z:\")(v));
}

/// A drive Arke ejects whose letter goes without any notice (a virtual disc drive a program
/// provides, #2111): the drives are looked at after the eject, whatever it answered, so the drive
/// is not left in the lists. The fake shell's eject says the drive is in use, which is the answer
/// that used to skip the look.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_gone_after_an_eject_without_a_notice_leaves_the_lists(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"C:\t");
    shell.ejectable.lock().push(PathBuf::from(r"Z:\"));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    open_home(cx, false);
    // What opening Home reads is over, and no read is held back for being too soon.
    std::thread::sleep(Duration::from_millis(100));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    // The letter is gone already, and nothing said so.
    set_drives(&shell, &['C']);
    side_menus::right_click(cx, "home-card Local Disk (Z:)");
    side_menus::pick(cx, &t!("sidebar.eject"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while view.update(cx, |v, _| lists(r"Z:\")(v)) {
        assert!(Instant::now() < deadline, "Z: still listed after the eject");
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!shell.ejects.lock().is_empty(), "the eject was asked for");
}

/// Without leaving Arke: Home reads the drives as it is shown.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_gone_without_a_notice_is_not_on_home_when_it_opens(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"C:\t");
    cx.executor().advance_clock(Duration::from_secs(5));
    set_drives(&shell, &['C']);
    open_home(cx, false);
    wait_until(cx, &view, "Z: no longer listed", |v| !lists(r"Z:\")(v));
}

/// Nor is it offered again once opening it failed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_that_fails_to_open_because_it_is_gone_is_taken_off(cx: &mut TestAppContext) {
    let (shell, _ws, view, cx) = window_with_z(cx, r"C:\t");
    cx.executor().advance_clock(Duration::from_secs(5));
    set_drives(&shell, &['C']);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"Z:\"), NavKind::New, cx);
    });
    wait_until(cx, &view, "Z: no longer listed", |v| !lists(r"Z:\")(v));
    wait_until(cx, &view, "the tab stays where it was", loaded(r"C:\t"));
}
