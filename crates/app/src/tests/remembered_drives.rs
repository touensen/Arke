// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: network drives Windows remembers but that aren't connected (#1972, #2453). They are
//! listed as such without asking their server; opening or expanding one connects it, and when that
//! fails the reason is shown.

use std::sync::atomic::AtomicUsize;

use super::screen::Screen;
use super::*;

const Z: &str = r"Z:\";
/// As a screen reader reads the drive while it is connected.
const NAME: &str = "Films (Z:)";

/// The network where `Z:` is mapped to a share its server doesn't have any more.
#[derive(Default)]
struct ShareGone {
    /// Times a drive was to be connected.
    asked: AtomicUsize,
}

impl ShareGone {
    fn error() -> std::io::Error {
        const BAD_NET_NAME: i32 = 67;
        std::io::Error::from_raw_os_error(BAD_NET_NAME)
    }

    /// What the user is told of it.
    fn reason() -> String {
        arke_core::net::describe(&Self::error(), true).0
    }
}

impl arke_core::net::NetProbe for ShareGone {
    fn unc(&self, path: &Path) -> Option<PathBuf> {
        path.starts_with(Z).then(|| PathBuf::from(r"\\nas\films"))
    }
    fn reach(&self, _server: &str) -> arke_core::net::Reach {
        arke_core::net::Reach::Up
    }
    fn reconnect(&self, path: &Path) -> Option<std::io::Result<()>> {
        assert!(!arke_core::fs::is_ui_thread(), "connected on the UI thread");
        path.starts_with(Z).then(|| {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Err(Self::error())
        })
    }
}

struct Window<'a> {
    fs: Arc<FakeFs>,
    shell: Arc<FakeShell>,
    probe: Arc<ShareGone>,
    ws: Entity<Workspace>,
    view: Entity<Explorer>,
    cx: &'a mut VisualTestContext,
}

/// A window on `C:\t` whose sidebar lists `Z:`, not connected, and has drawn it as such.
fn window(cx: &mut TestAppContext) -> Window<'_> {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: NAME.to_owned(),
        path: PathBuf::from(Z),
        kind: PlaceKind::Drive {
            remote: true,
            // As it was the last time it was connected.
            space: Some((1 << 30, 2 << 30)),
        },
    });
    shell.unconnected_drives.lock().push(PathBuf::from(Z));
    let probe = Arc::new(ShareGone::default());
    *shell.net_probe.lock() = Some(Arc::clone(&probe) as Arc<dyn arke_core::net::NetProbe>);
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    wait_for_mark(cx, true);
    Window {
        fs,
        shell,
        probe,
        ws,
        view,
        cx,
    }
}

/// Waits until a drive is drawn with the mark of one that isn't connected, or none is.
fn wait_for_mark(cx: &mut VisualTestContext, marked: bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if cx.debug_bounds("drive-badge Unconnected").is_some() == marked {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "marked: {marked} expected, known as unconnected: {}",
            crate::drive_looks::is_unconnected(Path::new(Z))
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn unconnected_name() -> String {
    format!("{NAME}, {}", t!("sidebar.drive_unconnected"))
}

/// The control with `role` labelled `name` is shown.
fn reads(cx: &mut VisualTestContext, role: &str, name: &str) -> bool {
    screen::connect(cx);
    Screen::read(cx).with_role(role).any(|n| n.label() == name)
}

/// The sidebar, Home and the collapsed sidebar all say so, without the space it had the last time,
/// and nothing asks its server; once it is connected they say so no longer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_that_isnt_connected_is_listed_as_such(cx: &mut TestAppContext) {
    let Window {
        shell, probe, cx, ..
    } = window(cx);
    let unconnected = unconnected_name();
    assert!(reads(cx, "TreeItem", &unconnected), "the sidebar");
    assert!(cx.debug_bounds("drive usage bar").is_none(), "no space");
    open_home(cx, false);
    assert!(reads(cx, "Button", &unconnected), "Home, with no space");
    assert_eq!(probe.asked.load(Ordering::SeqCst), 0, "only listed");

    // Connected by another program: the list is read again.
    shell.unconnected_drives.lock().clear();
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait_for_mark(cx, false);
    assert!(reads(cx, "TreeItem", NAME), "the sidebar");
    assert!(!reads(cx, "Button", &unconnected), "Home");

    shell.unconnected_drives.lock().push(PathBuf::from(Z));
    // From outside the window, as a drive's news comes: a window being updated is passed over.
    cx.cx.update(|cx| {
        crate::workspace::reload_places_everywhere(cx);
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.sidebar_collapsed = true, cx);
        });
    });
    // Home, which is still shown, has the mark.
    wait_for_mark(cx, true);
    let button: &'static str = format!("rail {unconnected}").leak();
    assert!(cx.debug_bounds(button).is_some(), "the column of icons");
}

/// #3029: a mapped drive whose server goes away while Arke runs is marked once the user comes back
/// to Arke, and stays marked when the list is read again, until it answers. One whose connection
/// Windows only let go for not being used isn't.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_whose_server_goes_away_is_marked(cx: &mut TestAppContext) {
    fn come_back(cx: &mut VisualTestContext) {
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
    }
    let Window { shell, cx, .. } = window(cx);
    let z = PathBuf::from(Z);
    let space = (z.clone(), (1 << 30, 2 << 30));
    shell.unconnected_drives.lock().clear();
    shell.disk_free.lock().push(space.clone());
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait_for_mark(cx, false);

    // Idle: it still answers.
    shell.lost_connections.lock().push(z);
    let answered = shell.disk_free.lock().len();
    come_back(cx);
    std::thread::sleep(Duration::from_millis(200));
    wait_for_mark(cx, false);

    shell.disk_free.lock().truncate(answered - 1);
    come_back(cx);
    wait_for_mark(cx, true);
    cx.cx.update(crate::workspace::reload_places_everywhere);
    std::thread::sleep(Duration::from_millis(200));
    wait_for_mark(cx, true);
    assert!(reads(cx, "TreeItem", &unconnected_name()), "the sidebar");

    shell.lost_connections.lock().clear();
    shell.disk_free.lock().push(space);
    come_back(cx);
    wait_for_mark(cx, false);
}

/// Expanding it in the sidebar connects it; it closes again when that fails, with its arrow, and
/// the pane says why over the folder it shows.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_that_cant_be_connected_closes_and_says_why(cx: &mut TestAppContext) {
    let Window {
        probe,
        ws,
        view,
        cx,
        ..
    } = window(cx);
    let reason = ShareGone::reason();
    click_drawn(cx, r"chev-0-Z:\");
    wait_until(cx, &view, "the reason", |v| {
        v.error.as_deref().is_some_and(|e| e.contains(&reason))
    });
    assert_eq!(probe.asked.load(Ordering::SeqCst), 1);
    assert!(view.update(cx, |v, _| loaded(r"C:\t")(v)), "stays");
    ws.update(cx, |ws, cx| {
        let sidebar = ws.sidebar().read(cx);
        let z = Path::new(Z);
        assert!(!sidebar.tree().is_open(z, false));
        assert!(!sidebar.tree().is_leaf(z), "it can be expanded again");
    });
}

/// Opening it says why it can't be connected, not that the disk in it can't be read: the disk is
/// not here to be asked about.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_that_cant_be_connected_isnt_taken_for_a_broken_disk(cx: &mut TestAppContext) {
    let Window {
        fs,
        shell,
        view,
        cx,
        ..
    } = window(cx);
    shell
        .broken_drives
        .lock()
        .push((PathBuf::from(Z), crate::shell::DriveFault::Unformatted));
    let listed = fs.listings_of(Path::new(r"C:\t"));
    let reason = ShareGone::reason();
    view.update(cx, |v, cx| v.navigate(PathBuf::from(Z), NavKind::New, cx));
    wait_until(cx, &view, "the reason", |v| {
        v.error.as_deref().is_some_and(|e| e.contains(&reason))
    });
    // Listed again only after the answer about the drive.
    wait_shell_in(cx, "the folder shown is listed again", || {
        fs.listings_of(Path::new(r"C:\t")) > listed
    });
    assert!(view.update(cx, |v, _| v.failed.is_none()), "no other page");
}
