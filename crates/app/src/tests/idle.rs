// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for idle cost: a window with nothing changing asks for no redraws, the progress ring
//! redraws on its own ~30 fps timer instead of every display frame, and with no window left Arke
//! frees its caches (`resident.rs`).

use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::droppable::Reason;
use crate::op_center::OpCenter;
use crate::shell::OpOutcome;

/// Animations on for the test's lifetime.
struct Motion;

impl Motion {
    fn on() -> Self {
        crate::motion::force_for_test(true);
        Self
    }
}

impl Drop for Motion {
    fn drop(&mut self) {
        crate::motion::force_for_test(false);
    }
}

/// Adds each notification of `entity` (each one asks for a redraw of the window) to `count`.
fn count_notifies<T: 'static>(
    cx: &mut VisualTestContext,
    entity: &Entity<T>,
    count: &Rc<Cell<usize>>,
) -> gpui::Subscription {
    let count = Rc::clone(count);
    cx.update(|_, cx| cx.observe(entity, move |_, _| count.set(count.get() + 1)))
}

/// Moves the test clock on by `total` in 10 ms steps, running what becomes ready.
fn let_time_pass(cx: &mut VisualTestContext, total: Duration) {
    let step = Duration::from_millis(10);
    let mut passed = Duration::ZERO;
    while passed < total {
        cx.executor().advance_clock(step);
        cx.run_until_parked();
        passed += step;
    }
}

/// Once a folder has loaded and nothing changes, nothing in the window asks for a redraw, so the
/// platform can stop drawing it (the vsync thread sleeps, see third_party/README.md).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_idle_window_asks_for_no_redraws(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\idle",
        vec![dir("docs"), file("a.txt", 10), file("b.txt", 20)],
    );
    let (ws, cx) = setup_workspace(cx, fs, r"C:\idle");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\idle"));
    // Opening a folder starts work on real threads (a check of the drive, then the folder sizes),
    // each answering with a redraw. The test clock runs far faster than they do, so letting it
    // pass first would end the settling before they answered, and the answers would count as
    // redraws of an idle window. Wait for them instead.
    let media = view.update(cx, |v, _| v.media.clone());
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        // Only the foreground changes what the check found, so once it says yes, the redraw it
        // asked for has been drawn and has handed the folders to the size worker.
        let drive_known = media.update(cx, |m, _| m.media_allowed(Path::new(r"C:\idle")));
        if drive_known && !view.update(cx, |v, _| v.folder_sizes_computing()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the drive check and the folder sizes"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let_time_pass(cx, Duration::from_secs(2));

    let redraws = Rc::new(Cell::new(0));
    let _workspace = count_notifies(cx, &ws, &redraws);
    let _explorer = count_notifies(cx, &view, &redraws);
    // The sidebar draws as a view of its own and asks for its own frames.
    let sidebar = ws.update(cx, |ws, _| ws.sidebar().clone());
    let _sidebar = count_notifies(cx, &sidebar, &redraws);
    // Other real threads (the places list, the drives' free space) answer in their own time too:
    // let a stretch of real time go by without a redraw before counting.
    let mut quiet = 0;
    while quiet < 10 {
        let before = redraws.get();
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
        quiet = if redraws.get() == before {
            quiet + 1
        } else {
            0
        };
        assert!(
            Instant::now() < deadline,
            "the window never stopped redrawing"
        );
    }
    let_time_pass(cx, Duration::from_secs(2));
    redraws.set(0);
    let_time_pass(cx, Duration::from_secs(5));
    assert_eq!(redraws.get(), 0, "an idle window kept asking for redraws");
}

/// While a job runs, the progress ring redraws about 30 times a second (not at the display's
/// refresh rate), and stops once the job is done.
#[gpui::test]
fn the_progress_ring_redraws_at_about_30_fps_and_stops_when_done(cx: &mut TestAppContext) {
    let _motion = Motion::on();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\ops", vec![file("a.txt", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\ops");
    wait_until(cx, &view, "load", loaded(r"C:\ops"));

    // Total unknown: the spinner.
    let (id, _progress) = cx.update(|_, cx| OpCenter::begin(cx, "copy", None));
    cx.run_until_parked();
    let redraws = Rc::new(Cell::new(0));
    let _explorer = count_notifies(cx, &view, &redraws);
    let_time_pass(cx, Duration::from_secs(1));
    // 30 ring frames, plus the job list's own 5 updates a second.
    let frames = redraws.get();
    assert!(
        (25..=45).contains(&frames),
        "{frames} redraws in a second while the spinner turns"
    );

    cx.update(|_, cx| OpCenter::finish::<String>(cx, id, "copy", &Ok(OpOutcome::Done)));
    let_time_pass(cx, Duration::from_millis(200));
    redraws.set(0);
    let_time_pass(cx, Duration::from_secs(1));
    assert!(
        redraws.get() <= 6,
        "{} redraws in a second after the job finished",
        redraws.get()
    );
}

/// With no window left, Arke frees its decoded and in-memory thumbnails and goes to background
/// priority; a new window brings normal priority back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn closing_the_last_window_frees_thumbnails(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100), file("b.png", 100)]);
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\pics");
    cx.update(|_, cx| crate::resident::watch(cx));
    wait_until(cx, &view, "load", loaded(r"C:\pics"));
    cx.simulate_keystrokes("ctrl-shift-2");
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx).len() < 2 {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let media = view.update(cx, |v, _| v.media.clone());
    assert!(media.read_with(cx, |m, _| m.decoded_bytes()) > 0);
    assert!(crate::media::thumb_cache().memory_bytes() > 0);
    assert!(!crate::resident::is_resident());

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(crate::resident::is_resident());
    assert_eq!(media.read_with(cx, |m, _| m.decoded_bytes()), 0);
    assert_eq!(media.read_with(cx, |m, _| m.loaded_count()), 0);
    assert_eq!(crate::media::thumb_cache().memory_bytes(), 0);

    crate::resident::leave();
    assert!(!crate::resident::is_resident());
    // A window was asked for and none opened (#933).
    cx.cx.update(crate::resident::enter_without_window);
    assert!(crate::resident::is_resident());
    crate::resident::leave();
}

/// Registers a cache that counts the times it is dropped and remembers why the last time, and
/// returns both.
fn counting_cache(cx: &mut gpui::App) -> (Rc<Cell<usize>>, Rc<Cell<Option<Reason>>>) {
    let dropped = Rc::new(Cell::new(0));
    let why = Rc::new(Cell::new(None));
    let (seen, last) = (Rc::clone(&dropped), Rc::clone(&why));
    crate::droppable::register(cx, "test cache", move |_, reason| {
        seen.set(seen.get() + 1);
        last.set(Some(reason));
    });
    (dropped, why)
}

/// The last window closing drops every registered cache, once, and a registered name is kept once
/// however often it registers.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn closing_the_last_window_drops_every_registered_cache(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\pics");
    let (dropped, why) = cx.update(|_, cx| {
        crate::resident::watch(cx);
        let _ = counting_cache(cx);
        counting_cache(cx)
    });
    cx.update(|_, cx| {
        let tests = crate::droppable::names(cx)
            .into_iter()
            .filter(|name| *name == "test cache")
            .count();
        assert_eq!(tests, 1);
    });
    assert_eq!(dropped.get(), 0);

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();

    assert!(crate::resident::is_resident());
    assert_eq!(dropped.get(), 1);
    assert_eq!(why.get(), Some(Reason::NoWindow));
    crate::resident::leave();
}

/// The system running short of memory drops every registered cache, saying why, and tells the
/// others who subscribed to it.
#[gpui::test]
fn low_memory_drops_every_registered_cache(cx: &mut TestAppContext) {
    let told = Rc::new(Cell::new(0));
    let (dropped, why) = cx.update(|cx| {
        crate::low_memory::watch(cx);
        let seen = Rc::clone(&told);
        crate::low_memory::subscribe(cx, move |_| seen.set(seen.get() + 1));
        counting_cache(cx)
    });

    arke_platform::memory::signal_low_memory();
    cx.run_until_parked();

    // At least once: the system itself may have signalled in the meantime.
    assert!(dropped.get() >= 1);
    assert_eq!(why.get(), Some(Reason::MemoryShort));
    assert!(told.get() >= 1);
}

/// Draws the window until `view` has at least `count` pictures decoded.
fn wait_for_pictures(view: &Entity<Explorer>, cx: &mut VisualTestContext, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(view, cx).len() < count {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A thumbnail of a file no window lists, decoded and held.
fn off_screen_picture(media: &Entity<crate::media::MediaStore>, cx: &mut VisualTestContext) {
    let key = crate::media::MediaKey::sized(
        std::path::Path::new(r"C:\elsewhere"),
        &file("far.png", 100),
        Some(96),
    )
    .expect("a thumbnail");
    let thumb = arke_core::thumbs::Thumbnail {
        width: 8,
        height: 8,
        rgba: vec![200; 8 * 8 * 4],
    };
    media.update(cx, |m, cx| m.deliver(key, Some(thumb), cx));
}

/// Memory running short frees the decoded thumbnails no visible window shows and keeps the ones it
/// does: those would be decoded again on the next frame, so dropping them only makes them blink
/// while the machine is struggling.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn low_memory_keeps_what_a_visible_window_shows(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100), file("b.png", 100)]);
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\pics");
    cx.update(|_, cx| crate::low_memory::watch(cx));
    wait_until(cx, &view, "load", loaded(r"C:\pics"));
    cx.simulate_keystrokes("ctrl-shift-2");
    wait_for_pictures(&view, cx, 2);
    let media = view.update(cx, |v, _| v.media.clone());
    off_screen_picture(&media, cx);
    let before = media.read_with(cx, |m, _| m.loaded_count());
    assert_eq!(before, 3);

    // Read before anything draws again, so what stays is what was kept, not what was decoded anew.
    let (pictures, wanted) = cx.update(|_, cx| {
        crate::low_memory::run_subscribers(cx);
        let media = media.read(cx);
        (media.loaded_count(), media.wanted_count())
    });

    assert_eq!(pictures, 2, "the two on screen stay, the one off it goes");
    assert!(wanted > 0, "what the window shows is still pinned");
}

/// A minimized window shows nothing, so what its views pinned counts as off screen and goes with
/// the rest; once it is restored and draws again, the thumbnails it shows are decoded again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn low_memory_frees_a_minimized_windows_thumbnails(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100), file("b.png", 100)]);
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\pics");
    wait_until(cx, &view, "load", loaded(r"C:\pics"));
    cx.simulate_keystrokes("ctrl-shift-2");
    wait_for_pictures(&view, cx, 2);
    let media = view.update(cx, |v, _| v.media.clone());
    let window = cx.update(|window, _| window.window_handle().window_id());

    // The test window can't be minimized: it stands in for one.
    let (pictures, wanted) = cx.update(|_, cx| {
        media.update(cx, |m, cx| m.drop_off_screen(&[window], cx));
        let media = media.read(cx);
        (media.loaded_count(), media.wanted_count())
    });
    assert_eq!((pictures, wanted), (0, 0));

    wait_for_pictures(&view, cx, 2);
    assert!(media.read_with(cx, |m, _| m.wanted_count()) > 0);
}

/// How many times the renderer was told the GPU isn't needed with no window open, and whether
/// that waits for file operations to end first (`resident.rs`). Whether it then lets the device go
/// depends on the user being away, which the renderer follows itself (the session, the display,
/// sleep): `letting_the_gpu_go_follows_the_app` in `third_party/gpui-pre-windows/src/platform.rs`
/// covers resident while present (kept), going away while resident (let go), coming back (made
/// ahead) and the last window closing while away (let go).
fn gpu_release(cx: &mut VisualTestContext) -> (usize, bool) {
    cx.cx.update(|cx| crate::resident::gpu_release_for_test(cx))
}

/// With nothing running, the renderer is told the GPU isn't needed as the last window closes
/// (#966), and again when a request that woke Arke opened no window.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_gpu_goes_with_the_last_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\idle", vec![file("a.txt", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\idle");
    cx.update(|_, cx| crate::resident::watch(cx));
    wait_until(cx, &view, "load", loaded(r"C:\idle"));
    assert_eq!(gpu_release(cx), (0, false), "a window is open");

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(crate::resident::is_resident());
    assert_eq!(gpu_release(cx), (1, false));

    // A window was asked for (the device starts again) and none opened: it goes again.
    crate::resident::leave();
    cx.cx.update(crate::resident::enter_without_window);
    assert_eq!(gpu_release(cx), (2, false));
    crate::resident::leave();
}

/// The menu processes follow the GPU's rule (#2157): ended with no window open and none needed
/// while the user is away, started again ahead as they come back or a window is asked for. With the
/// user present, or a window open, they stay. (The processes themselves aren't started in tests:
/// `shell_host/away.rs` records the steps.)
#[cfg(windows)]
#[gpui::test]
fn the_menu_hosts_follow_the_user_being_away(cx: &mut TestAppContext) {
    use crate::child_hosts::menu_host_user_presence as presence;
    use crate::shell_host::away_steps_for_test as steps;

    let fs = FakeFs::new();
    fs.insert_dir(r"C:\idle", vec![file("a.txt", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\idle");
    cx.update(|_, cx| crate::resident::watch(cx));
    wait_until(cx, &view, "load", loaded(r"C:\idle"));

    // A window is open: away or not, they stay.
    presence(Some("the session is locked"));
    assert!(steps().is_empty());
    presence(None);

    // No window open, the user present: resident keeps them.
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(crate::resident::is_resident());
    assert!(steps().is_empty(), "present: kept");

    // Away: ended. Back: made again ahead, before any window is asked for.
    presence(Some("the display is off"));
    assert_eq!(steps(), ["close"]);
    presence(None);
    assert_eq!(steps(), ["close", "rebuild"]);

    // Away again, then a window is asked for while still away: made again then.
    presence(Some("the session is locked"));
    assert_eq!(steps(), ["close", "rebuild", "close"]);
    crate::resident::leave();
    assert_eq!(steps(), ["close", "rebuild", "close", "rebuild"]);
    presence(None);
    assert_eq!(steps().len(), 4, "nothing more to start");
}

/// The last window closes while a copy runs: the GPU stays needed, since the copy may need a
/// window (a conflict, a failure), until the copy ends, told on the operation's own update rather
/// than after a wait.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_gpu_goes_once_file_operations_without_a_window_are_done(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\ops", vec![file("a.txt", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\ops");
    cx.update(|_, cx| crate::resident::watch(cx));
    wait_until(cx, &view, "load", loaded(r"C:\ops"));
    let (id, _progress) = cx.update(|_, cx| OpCenter::begin(cx, "copy", None));
    cx.run_until_parked();

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(crate::resident::is_resident());
    assert_eq!(gpu_release(cx), (0, true), "the copy still runs");

    cx.cx
        .update(|cx| OpCenter::finish::<String>(cx, id, "copy", &Ok(OpOutcome::Done)));
    cx.run_until_parked();
    assert_eq!(gpu_release(cx), (1, false), "the copy is done");
    crate::resident::leave();
}

/// A window asked for while the copy still runs keeps the GPU when the copy then ends.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_window_asked_for_meanwhile_keeps_the_gpu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\ops", vec![file("a.txt", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\ops");
    cx.update(|_, cx| crate::resident::watch(cx));
    wait_until(cx, &view, "load", loaded(r"C:\ops"));
    let (id, _progress) = cx.update(|_, cx| OpCenter::begin(cx, "copy", None));
    cx.run_until_parked();
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(gpu_release(cx), (0, true));

    crate::resident::leave();
    cx.cx
        .update(|cx| OpCenter::finish::<String>(cx, id, "copy", &Ok(OpOutcome::Done)));
    cx.run_until_parked();
    assert_eq!(gpu_release(cx), (0, false), "a window is on its way");
}
