// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the system's own icons in place of Arke's (#500, `system_look.rs`).

use super::*;
use crate::explorer::ViewMode;
use crate::settings::{FileIcons, SettingsStore};
use crate::shell::SystemIcon;

const DIR: &str = r"C:\work500";

fn use_icons(cx: &mut VisualTestContext, icons: FileIcons) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.file_icons = icons, cx));
    });
}

/// Whether the system's icon of `of` was drawn in the last frame.
fn drawn_with(cx: &mut VisualTestContext, of: &SystemIcon) -> bool {
    let id: &'static str = format!("system-icon {of:?}").leak();
    cx.debug_bounds(id).is_some()
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Draws until the system's icons of all of `icons` are there.
fn wait_drawn(cx: &mut VisualTestContext, icons: &[SystemIcon]) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        draw(cx);
        let missing: Vec<_> = icons.iter().filter(|of| !drawn_with(cx, of)).collect();
        if missing.is_empty() {
            return;
        }
        assert!(Instant::now() < deadline, "not drawn: {missing:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn of_type(ext: &str) -> SystemIcon {
    SystemIcon::Type(ext.into())
}

/// Files, folders, known folders and drives have the system's icons, each kind asked for once
/// whatever number of items has it; what the system has none for keeps Arke's.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn everything_has_the_systems_icons(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let mut entries = vec![
        dir("one"),
        dir("two"),
        file("plain", 1),
        file("odd.none", 1),
    ];
    entries.extend((0..20).map(|n| file(&format!("note {n}.txt"), 1)));
    fs.insert_dir(DIR, entries);
    let shell = Arc::new(FakeShell::default());
    shell.app_icon_types.lock().push("txt".to_owned());
    shell.extra_places.lock().push(Place {
        label: "Data (D:)".into(),
        path: PathBuf::from(r"D:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: Some((50, 100)),
        },
    });
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| loaded(DIR)(v) && v.places.len() > 1);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    draw(cx);
    assert!(shell.system_icons.lock().is_empty(), "Arke's own icons");

    use_icons(cx, FileIcons::System);
    let icons = [
        SystemIcon::Folder,
        of_type("txt"),
        of_type(""),
        SystemIcon::Known(KnownFolder::Desktop),
        SystemIcon::Drive(PathBuf::from(r"D:\")),
    ];
    wait_drawn(cx, &icons);
    assert!(!drawn_with(cx, &of_type("none")), "it has none: Arke's");
    let asked = |of: &SystemIcon| {
        shell
            .system_icons
            .lock()
            .iter()
            .filter(|a| *a == of)
            .count()
    };
    for of in icons.iter().chain([&of_type("none")]) {
        assert_eq!(asked(of), 1, "{of:?}");
    }

    // In the icons view too, at its size, and without the apps' badges.
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Icons, cx));
    wait_until(cx, &view, "the big icons", |_| asked(&of_type("txt")) == 2);
    wait_drawn(cx, &icons[..3]);
    assert!(cx.debug_bounds("app-badge").is_none());
    assert!(shell.app_icons.lock().is_empty());

    use_icons(cx, FileIcons::Arke);
    draw(cx);
    for of in &icons {
        assert!(!drawn_with(cx, of), "{of:?}");
    }
}

/// Kinds that look the same share one picture; another size is another picture.
#[test]
fn kinds_that_look_alike_share_a_picture() {
    let told = std::thread::spawn(|| {
        let (looks, shell) = (crate::system_look::Looks::default(), FakeShell::default());
        let read = |ext, side| looks.read(&shell, &of_type(ext), side).expect("an icon");
        let (a, b, big) = (read("a", 32), read("b", 32), read("a", 96));
        (Arc::ptr_eq(&a, &b), Arc::ptr_eq(&a, &big))
    });
    assert_eq!(told.join().expect("the reading thread"), (true, false));
}

/// Icons are read again when the system says they changed, and the old one stays until then.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changed_icons_are_read_again(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), DIR);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(DIR));
    use_icons(cx, FileIcons::System);
    let txt = of_type("txt");
    wait_drawn(cx, std::slice::from_ref(&txt));
    cx.update(|_, cx| crate::media::MediaStore::reread_icons(cx));
    draw(cx);
    assert!(drawn_with(cx, &txt), "as it was until the new one is there");
    wait_shell_in(cx, "it is read again", || {
        shell
            .system_icons
            .lock()
            .iter()
            .filter(|a| **a == txt)
            .count()
            == 2
    });
    // A drive that came or went changes nothing else.
    cx.update(|_, cx| crate::system_look::reread_drives(cx));
    draw(cx);
    let asked = shell
        .system_icons
        .lock()
        .iter()
        .filter(|a| **a == txt)
        .count();
    assert_eq!(asked, 2);
}
