// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the folder tree in the sidebar (`workspace/sidebar.rs`): double-clicking a row
//! expands it, as in File Explorer's navigation pane; the tree follows the current folder (#241);
//! This PC collapses to its heading.

use std::sync::Arc;

use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};

// The tree follows the folder after a frame and lists folders in the background: draw until done.
use super::kit::{change, draw_until as settle, refresh, right_click_at as right_click};
use super::*;
use crate::settings::SettingsStore;
use crate::shell::{Place, PlaceKind};

/// The file system the tree is drawn from: `C:\` with `music` and `work\reports\2026`.
fn fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("music"), dir("work")]);
    fs.insert_dir(r"C:\work", vec![dir("reports"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\work\reports", vec![dir("2026")]);
    fs.insert_dir(r"C:\work\reports\2026", vec![file("q4.pdf", 1)]);
    fs.insert_dir(r"C:\music", Vec::new());
    fs
}

/// A window on `start`, with the drive `C:` under This PC and the tree following the folder
/// (off by default since #416, these tests are about it).
fn window_at<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    start: &str,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    window_following(cx, fs, start, true)
}

/// A window on `start`, with the drive `C:` under This PC, with the tree following the folder or
/// not from the first frame.
fn window_following<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    start: &str,
    follow: bool,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    window_with_places(cx, fs, start, follow, Vec::new())
}

/// [`window_following`] with more places next to the drive `C:` (a mapped network drive, say).
fn window_with_places<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    start: &str,
    follow: bool,
    more: Vec<Place>,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_follow = follow, cx));
    });
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Local Disk (C:)".into(),
        path: PathBuf::from(r"C:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    shell.extra_places.lock().extend(more);
    let (ws, cx) = setup_workspace_with(cx, fs, shell, start);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(start)(v) && v.places.len() > 1
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    refresh(cx);
    (ws, cx)
}

/// A window on `C:\work`.
fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    window_at(cx, fs(), r"C:\work")
}

/// Where the sidebar draws the row with this label.
fn row(cx: &mut VisualTestContext, label: &str) -> gpui::Point<gpui::Pixels> {
    refresh(cx);
    let id: &'static str = Box::leak(format!("sidebar {label}").into_boxed_str());
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("no sidebar row {label}"))
        .center()
}

/// The sidebar draws a row with this label.
fn shows(cx: &mut VisualTestContext, label: &str) -> bool {
    let id: &'static str = Box::leak(format!("sidebar {label}").into_boxed_str());
    cx.debug_bounds(id).is_some()
}

/// The rows the sidebar marks as the current folder ("selected" for a screen reader).
fn marked(cx: &mut VisualTestContext) -> Vec<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .with_role("TreeItem")
        .filter(|n| n.selected() == Some(true))
        .map(|n| n.label().to_owned())
        .collect()
}

/// A click on the chevron drawn as `selector` (`chev-<depth>-<path>`, `fchev-` under the
/// favorites list), once the row is drawn.
fn click_chevron(cx: &mut VisualTestContext, selector: &str) {
    let selector: &'static str = selector.to_owned().leak();
    settle(cx, selector, |cx| cx.debug_bounds(selector).is_some());
    click_drawn(cx, selector);
}

fn expanded(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) -> bool {
    ws.update(cx, |ws, cx| {
        ws.sidebar().read(cx).tree().is_open(Path::new(path), false)
    })
}

/// Opens `path` in the active pane, as going there in any way does.
fn open(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) {
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(path), NavKind::New, cx);
    });
    wait_until(cx, &view, path, loaded(path));
}

fn click(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, click_count: usize) {
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count,
    });
    cx.run_until_parked();
}

fn double_click(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    click(cx, at, 1);
    click(cx, at, 2);
}

fn this_pc_collapsed(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .is_collapsed(crate::settings::SidebarSection::ThisPc)
    })
}

/// #242: a double-click on a tree row expands it (and a second one collapses it); the first click
/// still opens the folder, and a single click doesn't expand anything.
#[gpui::test]
fn double_clicking_a_tree_row_expands_it(cx: &mut TestAppContext) {
    // On the drive itself, so following the folder (#241) has nothing to open.
    let (ws, cx) = window_at(cx, fs(), r"C:\");
    let drive = PathBuf::from(r"C:\");
    refresh(cx);
    assert!(!expanded(&ws, cx, r"C:\"), "the drive itself starts closed");

    let at = row(cx, "Local Disk (C:)");
    double_click(cx, at);
    refresh(cx);
    assert!(expanded(&ws, cx, r"C:\"), "a double-click expands it");
    wait(cx, "subfolders not listed", |cx| {
        ws.update(cx, |ws, cx| {
            ws.sidebar()
                .read(cx)
                .tree()
                .children(&drive)
                .cloned()
                .flatten()
        })
        .is_some()
    });
    // Its subfolders are rows now.
    let _ = row(cx, "work");

    let at = row(cx, "Local Disk (C:)");
    double_click(cx, at);
    refresh(cx);
    assert!(
        !expanded(&ws, cx, r"C:\"),
        "another double-click collapses it"
    );
}

/// #241 #2192: the tree opens down to the folder the active pane shows and marks it; what it
/// opened stays open once the folder is elsewhere, as do the folders the user opened.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_tree_follows_the_current_folder(cx: &mut TestAppContext) {
    // `music` has a subfolder, so its row has a chevron to open it with.
    let fs = fs();
    fs.insert_dir(r"C:\music\jazz", Vec::new());
    let (ws, cx) = window_at(cx, fs, r"C:\work");
    settle(cx, "the drive opens to work", |cx| {
        expanded(&ws, cx, r"C:\") && shows(cx, "work")
    });
    assert!(
        !expanded(&ws, cx, r"C:\work"),
        "the current folder itself stays closed"
    );
    assert_eq!(marked(cx), ["work"], "and is the one marked");

    open(&ws, cx, r"C:\work\reports\2026");
    settle(cx, "the tree opens down to 2026", |cx| {
        expanded(&ws, cx, r"C:\work") && expanded(&ws, cx, r"C:\work\reports") && shows(cx, "2026")
    });

    // A folder the user opens is theirs.
    click_chevron(cx, r"chev-1-C:\music");
    assert!(expanded(&ws, cx, r"C:\music"));

    // Back on a folder right under the drive: what the tree opened for 2026 stays open.
    open(&ws, cx, r"C:\music");
    for _ in 0..5 {
        refresh(cx);
    }
    assert!(expanded(&ws, cx, r"C:\work"), "the followed branch stays");
    assert!(expanded(&ws, cx, r"C:\work\reports"));
    assert!(expanded(&ws, cx, r"C:\"), "music is under the drive");
    assert!(
        expanded(&ws, cx, r"C:\music"),
        "the user's folder stays open"
    );
    assert!(shows(cx, "2026"));
}

/// #2192: going to a folder in the tree that is not a sibling of the followed one (a click on its
/// row) leaves what following opened for the earlier folder open.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn clicking_a_tree_folder_keeps_the_followed_branch_open(cx: &mut TestAppContext) {
    let (ws, cx) = window_at(cx, fs(), r"C:\work");
    open(&ws, cx, r"C:\work\reports\2026");
    settle(cx, "the tree opens down to 2026", |cx| {
        expanded(&ws, cx, r"C:\work\reports") && shows(cx, "2026")
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let at = row(cx, "music");
    click(cx, at, 1);
    wait_until(cx, &view, "music opens", loaded(r"C:\music"));
    for _ in 0..5 {
        refresh(cx);
    }
    assert!(expanded(&ws, cx, r"C:\work"));
    assert!(expanded(&ws, cx, r"C:\work\reports"));
    assert!(shows(cx, "2026"));
}

/// #2193: leaving a mapped network drive for a local folder keeps the branch following opened
/// under it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_network_branch_stays_open_after_leaving_it(cx: &mut TestAppContext) {
    let fs = fs();
    fs.insert_dir(r"Z:\", vec![dir("share")]);
    fs.insert_dir(r"Z:\share", vec![dir("docs")]);
    fs.insert_dir(r"Z:\share\docs", vec![file("a.txt", 1)]);
    let net = Place {
        label: "share (Z:)".into(),
        path: PathBuf::from(r"Z:\"),
        kind: PlaceKind::Drive {
            remote: true,
            space: None,
        },
    };
    let (ws, cx) = window_with_places(cx, fs, r"Z:\share\docs", true, vec![net]);
    settle(cx, "the network drive opens to docs", |cx| {
        expanded(&ws, cx, r"Z:\") && expanded(&ws, cx, r"Z:\share")
    });
    open(&ws, cx, r"C:\music");
    for _ in 0..5 {
        refresh(cx);
    }
    assert!(expanded(&ws, cx, r"Z:\"), "the network drive stays open");
    assert!(expanded(&ws, cx, r"Z:\share"));
}

/// A branch the tree opened by itself and the user then closed stays closed while the folder
/// doesn't change, and is the user's from then on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn closing_a_followed_branch_is_left_alone(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    settle(cx, "the drive opens", |cx| expanded(&ws, cx, r"C:\"));
    click_chevron(cx, r"chev-0-C:\");
    for _ in 0..5 {
        refresh(cx);
    }
    assert!(
        !expanded(&ws, cx, r"C:\"),
        "not opened again behind the user"
    );
}

/// The This PC heading collapses the section (remembered); while it is collapsed the tree doesn't
/// follow, and expanded again it catches up.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn this_pc_collapses_and_stops_following(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    settle(cx, "the drive opens", |cx| expanded(&ws, cx, r"C:\"));
    assert!(shows(cx, "Local Disk (C:)"));

    let header = cx
        .debug_bounds("this-pc-header")
        .expect("This PC has a heading")
        .center();
    click(cx, header, 1);
    refresh(cx);
    assert!(this_pc_collapsed(cx), "kept in the settings");
    assert!(!shows(cx, "Local Disk (C:)"), "the drives are hidden");

    open(&ws, cx, r"C:\work\reports");
    for _ in 0..5 {
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !expanded(&ws, cx, r"C:\work"),
        "nothing is opened while This PC is collapsed"
    );

    let header = cx.debug_bounds("this-pc-header").unwrap().center();
    click(cx, header, 1);
    assert!(!this_pc_collapsed(cx));
    settle(cx, "the tree catches up with reports", |cx| {
        expanded(&ws, cx, r"C:\work") && shows(cx, "reports")
    });
    assert!(shows(cx, "Local Disk (C:)"));
}

/// The row of a folder deep in a long list is scrolled into view when the tree opens to it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_current_folder_is_scrolled_into_view(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("work")]);
    let mut many: Vec<Entry> = (1..=40).map(|i| dir(&format!("d{i:02}"))).collect();
    many.push(dir("zeta"));
    fs.insert_dir(r"C:\work", many);
    fs.insert_dir(r"C:\work\zeta", vec![dir("deep")]);
    fs.insert_dir(r"C:\work\zeta\deep", Vec::new());
    let (ws, cx) = window_at(cx, fs, r"C:\");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(480.)));
    refresh(cx);

    open(&ws, cx, r"C:\work\zeta\deep");
    settle(cx, "the row of deep is in view", |cx| {
        let (Some(frame), Some(row)) = (
            cx.debug_bounds("sidebar-places-frame"),
            cx.debug_bounds("sidebar deep"),
        ) else {
            return false;
        };
        row.top() >= frame.top() - gpui::px(1.) && row.bottom() <= frame.bottom() + gpui::px(1.)
    });
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow()) > gpui::px(0.),
        "the places had to scroll"
    );
}

/// `C:\work` with 3,000 folders, `d0000` to `d2999`: every tenth has one in it.
fn fs_with_very_many() -> Arc<FakeFs> {
    let fs = fs();
    let name = |n: usize| format!("d{n:04}");
    fs.insert_dir(r"C:\work", (0..3_000).map(|n| dir(&name(n))).collect());
    for n in 0..3_000_usize {
        let inside = n.is_multiple_of(10).then(|| dir("in"));
        fs.insert_dir(
            format!(r"C:\work\{}", name(n)),
            inside.into_iter().collect(),
        );
    }
    fs
}

/// The row with this label is drawn, all of it in view.
fn in_view(cx: &mut VisualTestContext, label: &str) -> bool {
    let row: &'static str = format!("sidebar {label}").leak();
    let (Some(frame), Some(row)) = (
        cx.debug_bounds("sidebar-places-frame"),
        cx.debug_bounds(row),
    ) else {
        return false;
    };
    row.top() >= frame.top() - gpui::px(1.) && row.bottom() <= frame.bottom() + gpui::px(1.)
}

/// How many of the 3,000 folders have a row drawn.
fn rows_drawn(cx: &mut VisualTestContext) -> usize {
    (0..3_000)
        .filter(|n| shows(cx, &format!("d{n:04}")))
        .count()
}

/// A folder with any number of subfolders shows them all (once only the first 500), with only the
/// rows in view drawn: the tree opens to one far down, the keyboard goes through them to the very
/// last and back out, and each loses its expand arrow once it is known to have nothing in it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_folder_with_very_many_subfolders_shows_them_all(cx: &mut TestAppContext) {
    let (ws, cx) = window_at(cx, fs_with_very_many(), r"C:\work");
    open(&ws, cx, r"C:\work\d2000");
    settle(cx, "d2000 is in view", |cx| in_view(cx, "d2000"));
    assert_eq!(marked(cx), ["d2000"]);
    // It is scrolled just into view, at an edge: a little further, so there are rows on both sides.
    let frame = cx
        .debug_bounds("sidebar-places-frame")
        .expect("the places are drawn");
    let to_middle = frame.center().y - row(cx, "d2000").y;
    cx.simulate_event(gpui::ScrollEvent {
        position: frame.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), to_middle)),
        ..gpui::ScrollEvent::default()
    });
    settle(cx, "its neighbours are drawn", |cx| {
        shows(cx, "d1998") && shows(cx, "d2002")
    });
    let drawn = rows_drawn(cx);
    assert!((10..100).contains(&drawn), "{drawn} rows");

    // The rows are one right under the other, whichever the tree looks for.
    let tops: Vec<f32> = ["d1998", "d1999", "d2000", "d2001", "d2002"]
        .map(|name| f32::from(row(cx, name).y))
        .to_vec();
    let steps: Vec<f32> = tops.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        steps.iter().all(|step| (step - steps[0]).abs() < 0.01) && steps[0] > 0.,
        "{steps:?}"
    );

    let leaf = |cx: &mut VisualTestContext, name: &str| {
        let path = Path::new(r"C:\work").join(name);
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).tree().is_leaf(&path))
    };
    settle(cx, "what is in view is looked into", |cx| {
        leaf(cx, "d1999") && leaf(cx, "d2001")
    });
    assert!(!leaf(cx, "d2000") && !leaf(cx, "d2010"));
    assert!(!leaf(cx, "d2998"), "not looked into yet");

    // The keyboard: from the folder shown, one row up and down, and past the ones drawn.
    let cursor = |cx: &mut VisualTestContext| {
        ws.update(cx, |ws, cx| {
            let cursor = ws.sidebar().read(cx).cursor();
            cursor.and_then(|key| key.rsplit('\\').next().map(str::to_owned))
        })
    };
    for _ in 0..6 {
        if super::sidebar_keys::keyboard_region(cx) == "sidebar" {
            break;
        }
        super::kit::key(cx, "shift-f6");
    }
    assert_eq!(cursor(cx).as_deref(), Some("d2000"));
    super::kit::key(cx, "down");
    assert_eq!(cursor(cx).as_deref(), Some("d2001"));
    super::kit::key(cx, "up");
    super::kit::key(cx, "up");
    super::kit::key(cx, "up");
    assert_eq!(cursor(cx).as_deref(), Some("d1998"));
    // Two at once, before anything is drawn.
    cx.simulate_keystrokes("up up up");
    assert_eq!(cursor(cx).as_deref(), Some("d1995"));
    for _ in 0..60 {
        super::kit::key(cx, "down");
    }
    assert_eq!(cursor(cx).as_deref(), Some("d2055"));
    settle(cx, "the row is scrolled to", |cx| in_view(cx, "d2055"));

    // Right opens it and goes in; Left goes out, closes it and goes to the folder they are in.
    for _ in 0..5 {
        super::kit::key(cx, "down");
    }
    super::kit::key(cx, "right");
    settle(cx, "d2060 is open", |cx| shows(cx, "in"));
    super::kit::key(cx, "right");
    assert_eq!(cursor(cx).as_deref(), Some("in"));
    super::kit::key(cx, "left");
    assert_eq!(cursor(cx).as_deref(), Some("d2060"));
    super::kit::key(cx, "left");
    assert!(!expanded(&ws, cx, r"C:\work\d2060"));
    super::kit::key(cx, "left");
    assert_eq!(cursor(cx).as_deref(), Some("work"));
    settle(cx, "its row is scrolled to", |cx| in_view(cx, "work"));
    assert!(rows_drawn(cx) < 100);
    super::kit::key(cx, "down");
    assert_eq!(cursor(cx).as_deref(), Some("d0000"));

    // The last of them, and from there on scrolled into view as they are looked into.
    super::kit::key(cx, "end");
    super::kit::key(cx, "up");
    settle(cx, "the end is scrolled to", |cx| shows(cx, "d2999"));
    settle(cx, "the end is looked into", |cx| leaf(cx, "d2999"));
}

/// #2477: so is the row of a folder on a mapped drive, which is under Network, once the slower
/// listing of the folders above it is in.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_current_folder_on_a_network_drive_is_scrolled_into_view(cx: &mut TestAppContext) {
    let fs = fs();
    let mut many: Vec<Entry> = (1..=40).map(|i| dir(&format!("d{i:02}"))).collect();
    many.push(dir("zeta"));
    fs.insert_dir(r"Z:\", many);
    fs.insert_dir(r"Z:\zeta", vec![dir("deep")]);
    fs.insert_dir(r"Z:\zeta\deep", Vec::new());
    let net = Place {
        label: "share (Z:)".into(),
        path: PathBuf::from(r"Z:\"),
        kind: PlaceKind::Drive {
            remote: true,
            space: None,
        },
    };
    let (ws, cx) = window_with_places(cx, fs, r"C:\music", true, vec![net]);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(480.)));
    refresh(cx);

    open(&ws, cx, r"Z:\zeta\deep");
    settle(cx, "the row of deep is in view", |cx| {
        let frame = cx.debug_bounds("sidebar-places-frame");
        let deep = cx.debug_bounds("sidebar deep");
        matches!(
            (frame, deep),
            (Some(f), Some(d))
                if d.top() >= f.top() - gpui::px(1.) && d.bottom() <= f.bottom() + gpui::px(1.)
        )
    });
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_offset()) < gpui::px(0.),
        "the sidebar scrolled"
    );
}

/// A long `C:\work` with `zeta\deep` at its end, the window short: following `deep` has to scroll.
fn deep_window(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("work")]);
    let mut many: Vec<Entry> = (1..=40).map(|i| dir(&format!("d{i:02}"))).collect();
    many.push(dir("zeta"));
    fs.insert_dir(r"C:\work", many);
    fs.insert_dir(r"C:\work\zeta", vec![dir("deep")]);
    fs.insert_dir(r"C:\work\zeta\deep", Vec::new());
    let (ws, cx) = window_at(cx, fs, r"C:\");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(480.)));
    refresh(cx);
    (ws, cx)
}

/// #424 (it was #307: stay on the favorite): working in a folder inside a favorite, the tree
/// opens under This PC and the sidebar scrolls to the folder's row there, as File Explorer does.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn inside_a_favorite_the_sidebar_scrolls_to_the_folder(cx: &mut TestAppContext) {
    let (ws, cx) = deep_window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![PathBuf::from(r"C:\work")]);
    });
    open(&ws, cx, r"C:\work\zeta\deep");
    settle(cx, "the tree opens to deep", |cx| {
        expanded(&ws, cx, r"C:\work\zeta")
    });
    for _ in 0..5 {
        refresh(cx);
    }
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow()) > gpui::px(0.),
        "the places overflow"
    );
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_offset()) < gpui::px(0.),
        "the sidebar scrolled"
    );
    settle(cx, "deep is in view", |cx| {
        let frame = cx.debug_bounds("sidebar-places-frame");
        let deep = cx.debug_bounds("sidebar deep");
        matches!(
            (frame, deep),
            (Some(f), Some(d)) if d.top() >= f.top() && d.bottom() <= f.bottom()
        )
    });
}

/// #299: following the folder turned off, the tree opens only where the user opens it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn following_the_folder_can_be_turned_off(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    settle(cx, "the drive opens to work", |cx| {
        expanded(&ws, cx, r"C:\")
    });
    change(cx, |st| st.sidebar_follow = false);
    open(&ws, cx, r"C:\work\reports\2026");
    for _ in 0..5 {
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!expanded(&ws, cx, r"C:\work"), "nothing more is opened");
    assert!(expanded(&ws, cx, r"C:\"), "what was open stays open");
}

/// The favorite tiles are drawn whole under Home while the tree opens to the current folder on
/// start: following the folder doesn't scroll them away or leave them cut.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_tiles_stay_in_view_while_the_tree_follows(cx: &mut TestAppContext) {
    let (_ws, cx) = window_at(cx, fs(), r"C:\work\reports\2026");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.favorites =
                        Some(vec![PathBuf::from(r"C:\music"), PathBuf::from(r"C:\work")]);
                },
                cx,
            );
        });
    });
    settle(cx, "the tree opened to 2026", |cx| shows(cx, "2026"));
    refresh(cx);
    let frame = cx
        .debug_bounds("sidebar-places-frame")
        .expect("the places are drawn");
    let tiles = cx.debug_bounds("pin-tiles").expect("the tiles are drawn");
    assert!(tiles.size.height > gpui::px(40.), "{tiles:?}");
    for slot in ["tile-slot-0", "tile-slot-1"] {
        let tile = cx.debug_bounds(slot).expect("a tile");
        assert!(
            tile.top() >= frame.top() - gpui::px(1.)
                && tile.bottom() <= frame.bottom() + gpui::px(1.),
            "{slot} {tile:?} in {frame:?}"
        );
    }
}

/// Opens the menu of the sidebar's empty space, as a right click below the tabs does.
fn open_space_menu(cx: &mut VisualTestContext) {
    refresh(cx);
    let at = cx
        .debug_bounds("tab-list-end")
        .expect("the end of the tab list is drawn")
        .center();
    right_click(cx, at);
}

/// The open menu's row for "Expand to open folder": its place and whether it is checked.
fn follow_row(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> (usize, bool) {
    let label = t!("sidebar.follow_folder").into_owned();
    let labels = ws
        .update(cx, |ws, _| ws.menu_labels())
        .expect("a menu is open");
    let ix = labels
        .iter()
        .position(|l| *l == label)
        .unwrap_or_else(|| panic!("no {label:?} in {labels:?}"));
    let checks = ws
        .update(cx, |ws, _| ws.menu_checks())
        .expect("a menu is open");
    (ix, checks[ix])
}

fn follow_setting(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.sidebar_follow)
}

/// #416: a new install doesn't open the tree to the current folder; the menu of the sidebar's
/// empty space has the item, unchecked, and choosing it turns following on, opens the tree to
/// the folder and saves the setting.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn the_tree_does_not_follow_until_the_menu_turns_it_on(cx: &mut TestAppContext) {
    let (ws, cx) = window_following(cx, fs(), r"C:\work\reports\2026", false);
    for _ in 0..5 {
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!expanded(&ws, cx, r"C:\work"), "nothing opened by itself");
    assert!(!follow_setting(cx));

    open_space_menu(cx);
    let (ix, checked) = follow_row(&ws, cx);
    assert!(!checked, "off, so no check");
    side_menus::pick_row(cx, ix);
    settle(cx, "the tree opens to 2026", |cx| {
        expanded(&ws, cx, r"C:\work\reports")
    });
    assert!(follow_setting(cx));
    assert!(expanded(&ws, cx, r"C:\"), "the drive is open too");
    // What is written is what is read back.
    let saved = cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.clone());
    let bytes = serde_json::to_vec(&saved).expect("settings serialize");
    let back: crate::settings::Settings = serde_json::from_slice(&bytes).expect("settings read");
    assert!(back.sidebar_follow);

    open_space_menu(cx);
    assert!(follow_row(&ws, cx).1, "on, so checked");
}

/// #416: turned off from the menu, the tree stays as it is: nothing closes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn turning_following_off_from_the_menu_leaves_the_tree(cx: &mut TestAppContext) {
    let (ws, cx) = window_at(cx, fs(), r"C:\work\reports\2026");
    settle(cx, "the tree opens to 2026", |cx| {
        expanded(&ws, cx, r"C:\work\reports")
    });
    open_space_menu(cx);
    let (ix, checked) = follow_row(&ws, cx);
    assert!(checked, "on, so checked");
    side_menus::pick_row(cx, ix);
    refresh(cx);
    assert!(!follow_setting(cx));
    assert!(expanded(&ws, cx, r"C:\work") && expanded(&ws, cx, r"C:\work\reports"));
    assert!(expanded(&ws, cx, r"C:\"));

    open_space_menu(cx);
    assert!(!follow_row(&ws, cx).1, "off, so no check");
}

fn favorite_expanded(ws: &Entity<Workspace>, cx: &mut VisualTestContext, path: &str) -> bool {
    ws.update(cx, |ws, cx| {
        ws.sidebar().read(cx).tree().is_open(Path::new(path), true)
    })
}

/// #424: following the folder opens the tree under This PC only. A favorite that holds the
/// current folder stays closed, as the user left it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn following_a_folder_in_a_favorite_leaves_the_favorite_closed(cx: &mut TestAppContext) {
    let (ws, cx) = window_at(cx, fs(), r"C:\work");
    change(cx, |st| st.pinned = vec![PathBuf::from(r"C:\work")]);
    open(&ws, cx, r"C:\work\reports\2026");
    settle(cx, "the tree opens to 2026", |cx| {
        expanded(&ws, cx, r"C:\work\reports")
    });
    assert!(expanded(&ws, cx, r"C:\work"), "This PC's row opened");
    assert!(
        !favorite_expanded(&ws, cx, r"C:\work"),
        "the favorite's row stays closed"
    );
    assert!(!favorite_expanded(&ws, cx, r"C:\work\reports"));
}

/// #1486 (it was #424: nothing opened): the current folder is a favorite: the tree under This PC
/// opens to it all the same, while the favorite's own row stays the one marked (the twin under
/// This PC is not, so a screen reader hears one selected row) and the favorite stays closed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_favorite_that_is_the_current_folder_is_marked_and_the_tree_opens_to_it(
    cx: &mut TestAppContext,
) {
    // Following is off while the window goes to the favorite, so the tree is still closed.
    let (ws, cx) = window_following(cx, fs(), r"C:\music", false);
    change(cx, |st| st.pinned = vec![PathBuf::from(r"C:\work\reports")]);
    open(&ws, cx, r"C:\work\reports");
    refresh(cx);
    change(cx, |st| st.sidebar_follow = true);
    settle(cx, "the tree opens to reports", |cx| {
        expanded(&ws, cx, r"C:\") && expanded(&ws, cx, r"C:\work")
    });
    assert!(
        !expanded(&ws, cx, r"C:\work\reports"),
        "the current folder itself stays closed"
    );
    assert!(!favorite_expanded(&ws, cx, r"C:\work\reports"));
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).favorite_selected()),
        "the favorite's row is the selected one"
    );
    assert_eq!(
        marked(cx),
        ["reports"],
        "one row is selected, not the favorite and its twin"
    );
}

/// #1486: the favorite that was the current folder is unpinned: the tree is open to the folder
/// already, and its row under This PC is the marked one now.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn unpinning_the_current_folder_marks_its_row_in_the_tree(cx: &mut TestAppContext) {
    let (ws, cx) = window_following(cx, fs(), r"C:\music", false);
    change(cx, |st| st.pinned = vec![PathBuf::from(r"C:\work\reports")]);
    open(&ws, cx, r"C:\work\reports");
    refresh(cx);
    change(cx, |st| st.sidebar_follow = true);
    settle(cx, "the tree opens to reports", |cx| {
        expanded(&ws, cx, r"C:\work")
    });
    assert!(expanded(&ws, cx, r"C:\"));

    change(cx, |st| st.pinned = Vec::new());
    settle(cx, "the row under This PC is marked", |cx| {
        !ws.update(cx, |ws, cx| ws.sidebar().read(cx).favorite_selected())
            && marked(cx) == ["reports"]
    });
    assert!(expanded(&ws, cx, r"C:\work"), "still open");
}

/// #1486: a favorite shown as a tile that is the current folder: the tree opens to it, and the
/// sidebar doesn't scroll the tile out of view to show the row under This PC.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_favorite_tile_that_is_the_current_folder_stays_in_view_while_the_tree_opens(
    cx: &mut TestAppContext,
) {
    let (ws, cx) = deep_window(cx);
    change(cx, |st| {
        st.favorites = Some(vec![PathBuf::from(r"C:\work\zeta\deep")]);
    });
    open(&ws, cx, r"C:\work\zeta\deep");
    settle(cx, "the tree opens to deep", |cx| {
        expanded(&ws, cx, r"C:\work\zeta")
    });
    for _ in 0..5 {
        refresh(cx);
    }
    assert!(
        ws.update(cx, |ws, cx| ws.sidebar().read(cx).places_overflow()) > gpui::px(0.),
        "the places overflow"
    );
    let frame = cx
        .debug_bounds("sidebar-places-frame")
        .expect("the places are drawn");
    let tile = cx.debug_bounds("tile-slot-0").expect("the tile is drawn");
    assert!(
        tile.top() >= frame.top() - gpui::px(1.) && tile.bottom() <= frame.bottom() + gpui::px(1.),
        "the tile {tile:?} stays in {frame:?}"
    );
    assert_eq!(marked(cx), ["deep"], "the tile, not its twin as well");
}

/// #424: a favorite's row and the row of the same folder under This PC open and close on their
/// own, whichever is clicked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_favorite_and_its_twin_under_this_pc_open_on_their_own(cx: &mut TestAppContext) {
    let (ws, cx) = window_following(cx, fs(), r"C:\music", false);
    change(cx, |st| st.pinned = vec![PathBuf::from(r"C:\work")]);
    refresh(cx);
    // The drive open, so This PC draws a row for `work` too.
    if !expanded(&ws, cx, r"C:\") {
        click_chevron(cx, r"chev-0-C:\");
    }
    click_chevron(cx, r"fchev-0-C:\work");
    assert!(favorite_expanded(&ws, cx, r"C:\work"));
    assert!(!expanded(&ws, cx, r"C:\work"), "This PC's row stays closed");

    click_chevron(cx, r"chev-1-C:\work");
    assert!(favorite_expanded(&ws, cx, r"C:\work") && expanded(&ws, cx, r"C:\work"));

    click_chevron(cx, r"fchev-0-C:\work");
    assert!(!favorite_expanded(&ws, cx, r"C:\work"));
    assert!(
        expanded(&ws, cx, r"C:\work"),
        "closing one leaves the other"
    );
}

/// #673: a drive's usage bar stays inside its row at every density. A compact row was shorter
/// than the line, the gap and the bar, so the bar hung below the row and the last drive's was cut
/// off where the places end.
#[gpui::test]
fn a_drives_usage_bar_stays_inside_its_row(cx: &mut TestAppContext) {
    use crate::settings::Density;
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Local Disk (C:)".into(),
        path: PathBuf::from(r"C:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: Some((40, 100)),
        },
    });
    let (ws, cx) = setup_workspace_with(cx, fs(), shell, r"C:\work");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\work")(v) && v.places.len() > 1
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    for density in [Density::Compact, Density::Standard, Density::Comfortable] {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.density = density, cx));
        });
        refresh(cx);
        let row = cx
            .debug_bounds("sidebar Local Disk (C:)")
            .expect("the drive's row is drawn");
        let bar = cx
            .debug_bounds("drive usage bar")
            .expect("the drive's usage bar is drawn");
        assert!(
            bar.top() > row.top() && bar.bottom() <= row.bottom(),
            "{density:?}: the bar {bar:?} is inside its row {row:?}"
        );
    }
}

/// Opens `work` and, under it, `reports` in the tree (`reports` has `2026` in it).
fn open_work_and_reports(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    settle(cx, "the drive opens to work", |cx| {
        expanded(ws, cx, r"C:\") && shows(cx, "work")
    });
    click_chevron(cx, r"chev-1-C:\work");
    settle(cx, "work lists reports", |cx| shows(cx, "reports"));
    click_chevron(cx, r"chev-2-C:\work\reports");
    settle(cx, "reports lists 2026", |cx| shows(cx, "2026"));
}

/// The subfolders the tree has listed for `dir`.
fn listed(ws: &Entity<Workspace>, cx: &mut VisualTestContext, dir: &str) -> Option<Vec<PathBuf>> {
    ws.update(cx, |ws, cx| {
        ws.sidebar()
            .read(cx)
            .tree()
            .children(Path::new(dir))
            .cloned()
            .flatten()
            .map(|list| list.to_vec())
    })
}

/// #914: a folder deleted with Arke, with things in it, leaves the tree at once, with what the
/// tree had open under it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_folder_deleted_in_arke_leaves_the_tree(cx: &mut TestAppContext) {
    let (ws, cx) = window(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    open_work_and_reports(&ws, cx);
    assert!(expanded(&ws, cx, r"C:\work\reports"));

    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.delete_dropped(vec![PathBuf::from(r"C:\work\reports")], true, window, cx);
        });
    });
    settle(cx, "reports leaves the tree", |cx| !shows(cx, "reports"));
    assert!(!shows(cx, "2026"), "nor does what was under it");
    assert!(!expanded(&ws, cx, r"C:\work\reports"));
    assert_eq!(listed(&ws, cx, r"C:\work\reports"), None);
    assert_eq!(listed(&ws, cx, r"C:\work"), Some(Vec::new()));
    assert!(expanded(&ws, cx, r"C:\work"), "its parent stays open");
}

/// #914: a folder another program deletes or makes leaves or joins the tree as the watcher
/// reports it, the new one in its place in the order.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn folders_made_and_deleted_outside_arke_follow_in_the_tree(cx: &mut TestAppContext) {
    let fs = fs();
    let (ws, cx) = window_at(cx, Arc::clone(&fs), r"C:\work");
    open_work_and_reports(&ws, cx);

    fs.add_entry(Path::new(r"C:\work"), dir("alpha"));
    fs.emit_changed(Path::new(r"C:\work"), &["alpha"]);
    settle(cx, "alpha joins the tree", |cx| shows(cx, "alpha"));
    assert_eq!(
        listed(&ws, cx, r"C:\work"),
        Some(vec![
            PathBuf::from(r"C:\work\alpha"),
            PathBuf::from(r"C:\work\reports")
        ])
    );

    fs.remove_dir(Path::new(r"C:\work\reports"));
    fs.emit_changed(Path::new(r"C:\work"), &["reports"]);
    settle(cx, "reports leaves the tree", |cx| !shows(cx, "reports"));
    assert!(!shows(cx, "2026"));
    assert!(!expanded(&ws, cx, r"C:\work\reports"));
    assert_eq!(
        listed(&ws, cx, r"C:\work"),
        Some(vec![PathBuf::from(r"C:\work\alpha")])
    );
}

/// #914: the watcher lost changes (the list reads the folder again): so does the tree.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_rescan_reads_the_folder_in_the_tree_again(cx: &mut TestAppContext) {
    let fs = fs();
    let (ws, cx) = window_at(cx, Arc::clone(&fs), r"C:\work");
    open_work_and_reports(&ws, cx);

    fs.remove_dir(Path::new(r"C:\work\reports"));
    fs.emit(Path::new(r"C:\work"), &arke_core::fs::WatchEvent::Rescan);
    settle(cx, "reports leaves the tree", |cx| !shows(cx, "reports"));
    assert_eq!(listed(&ws, cx, r"C:\work"), Some(Vec::new()));
}
