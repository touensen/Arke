// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drives are drawn as what they are (#2421), with the icon they were given in Windows (#1882),
//! and a disc by its name with no bar that is always full (#2317).

use std::sync::Arc;

use super::*;
use crate::drive_looks::DriveLook;
use crate::shell::{Place, PlaceKind};

fn drive(label: &str, root: &str, remote: bool, space: Option<(u64, u64)>) -> Place {
    Place {
        label: label.to_owned(),
        path: PathBuf::from(root),
        kind: PlaceKind::Drive { remote, space },
    }
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.debug_bounds(selector).is_some()
}

/// The list is in first; what each drive is comes after it, and the sidebar and Home both follow.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn drives_are_drawn_as_what_they_are(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\w", 1);
    let shell = Arc::new(FakeShell::default());
    let half = Some((1 << 30, 2 << 30));
    shell.extra_places.lock().extend([
        drive("Backup (E:)", r"E:\", false, half),
        drive("Music (F:)", r"F:\", false, half),
        drive("Balatro (G:)", r"G:\", false, Some((0, 1 << 30))),
        drive("CD Drive (H:)", r"H:\", false, None),
        drive("Work (I:)", r"I:\", false, half),
        drive("Media (R:)", r"R:\", true, None),
    ]);
    shell.drive_looks.lock().extend([
        (PathBuf::from(r"E:\"), DriveLook::External),
        (PathBuf::from(r"F:\"), DriveLook::Stick),
        (PathBuf::from(r"G:\"), DriveLook::Disc),
        (PathBuf::from(r"H:\"), DriveLook::EmptyDisc),
        // One that was given an icon keeps it, whatever it is.
        (PathBuf::from(r"I:\"), DriveLook::External),
    ]);
    shell
        .drive_icons
        .lock()
        .push((PathBuf::from(r"I:\"), PathBuf::from(r"I:\work.ico")));
    let (ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\w")(v) && v.places.len() > 5
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    let icons = [
        "place-icon DriveUsb",
        "place-icon DriveStick",
        "place-icon Disc",
        "place-icon DiscEmpty",
        "place-icon NetDrive",
        "drive-own-icon",
    ];
    let wait_for_icons = |cx: &mut VisualTestContext, place: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while let Some(missing) = icons.iter().find(|icon| !drawn(cx, icon)) {
            assert!(Instant::now() < deadline, "{place}: no {missing}");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // Nothing asks for a redraw here: the views follow what is found by themselves.
    wait_for_icons(cx, "the sidebar");
    // Home alone, without the sidebar's icons.
    ws.update(cx, |_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.sidebar_collapsed = true, cx);
        });
    });
    open_home(cx, false);
    wait_for_icons(cx, "Home");
}
