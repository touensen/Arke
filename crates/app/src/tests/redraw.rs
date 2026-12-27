// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Views redraw when the shared state they draw from changes, in every window and tab
//! (`redraw.rs`). With view caching a view is drawn again only when it was notified, so each test
//! checks both: that the view was notified, and that it was drawn again.

use std::cell::Cell;
use std::rc::Rc;

use gpui::px;

use super::*;
use crate::saved_workspaces::WorkspaceStore;
use crate::settings::SettingsStore;
use crate::shelf::ShelfStore;

/// One view, and how often it was notified and drawn since [`Watched::new`].
struct Watched {
    name: &'static str,
    id: gpui::EntityId,
    renders: usize,
    notified: Rc<Cell<usize>>,
    _observe: gpui::Subscription,
}

impl Watched {
    fn new<V: 'static>(name: &'static str, view: &Entity<V>, cx: &mut VisualTestContext) -> Self {
        let notified = Rc::new(Cell::new(0));
        let count = Rc::clone(&notified);
        let observe = cx.update(|_, cx| cx.observe(view, move |_, _| count.set(count.get() + 1)));
        Self {
            name,
            id: view.entity_id(),
            renders: crate::redraw::renders(view.entity_id()),
            notified,
            _observe: observe,
        }
    }

    fn notified(&self) -> bool {
        self.notified.get() > 0
    }

    fn drawn_again(&self) -> bool {
        crate::redraw::renders(self.id) > self.renders
    }
}

/// Each of `views` was notified and drawn again since it was watched.
fn assert_redrawn(views: &[Watched], change: &str) {
    for view in views {
        assert!(view.notified(), "{}: not notified when {change}", view.name);
        assert!(
            view.drawn_again(),
            "{}: not drawn again when {change}",
            view.name
        );
    }
}

/// A window on `C:\a` and a second one on `C:\b`, both loaded and drawn.
fn two_windows(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    gpui::WindowHandle<Workspace>,
    &mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\a", 3);
    fs.insert_many(r"C:\b", 3);
    let services = Services {
        fs: Arc::clone(&fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "first window loads", loaded(r"C:\a"));
    let second = cx.add_window(move |window, cx| {
        Workspace::new(
            services,
            PathBuf::from(r"C:\b"),
            false,
            None,
            None,
            Instant::now(),
            window,
            cx,
        )
    });
    let other = second
        .update(cx, |ws, _, _| ws.active_view().clone())
        .unwrap();
    wait_until(cx, &other, "second window loads", loaded(r"C:\b"));
    (ws, second, cx)
}

/// The workspace, its sidebar and its active list, watched.
fn watch_window(
    which: [&'static str; 3],
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Watched> {
    let (sidebar, list) = ws.update(cx, |ws, _| (ws.sidebar().clone(), ws.active_view().clone()));
    vec![
        Watched::new(which[0], ws, cx),
        Watched::new(which[1], &sidebar, cx),
        Watched::new(which[2], &list, cx),
    ]
}

/// The views of both windows, watched; without their lists unless `lists`.
fn watch_both(
    ws: &Entity<Workspace>,
    second: gpui::WindowHandle<Workspace>,
    lists: bool,
    cx: &mut VisualTestContext,
) -> Vec<Watched> {
    let other = second.update(cx, |_, _, cx| cx.entity()).unwrap();
    let mut views = watch_window(["workspace", "sidebar", "list"], ws, cx);
    views.extend(watch_window(
        [
            "second window's workspace",
            "second window's sidebar",
            "second window's list",
        ],
        &other,
        cx,
    ));
    if !lists {
        views.retain(|view| !view.name.ends_with("list"));
    }
    views
}

/// A setting changed in one window redraws what shows the settings in every window.
#[gpui::test]
fn changing_a_setting_redraws_every_window(cx: &mut TestAppContext) {
    let (ws, second, cx) = two_windows(cx);
    let views = watch_both(&ws, second, true, cx);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.show_checkboxes = !st.show_checkboxes, cx);
        });
    });
    cx.run_until_parked();
    assert_redrawn(&views, "a setting changes");
}

/// Dragging a column's width in one window redraws the lists of every window, and tells the list
/// of a tab in the background, which would otherwise show the old width when it comes back.
#[gpui::test]
fn dragging_a_column_width_redraws_every_list(cx: &mut TestAppContext) {
    let (ws, second, cx) = two_windows(cx);
    let behind = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.dispatch_action(NewTab);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        assert_eq!(tab_paths(ws, cx).len(), 2, "a second tab");
    });
    let in_front = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_ne!(in_front, behind, "the new tab is in front");
    let other = second
        .update(cx, |ws, _, _| ws.active_view().clone())
        .unwrap();
    let drawn = [
        Watched::new("list", &in_front, cx),
        Watched::new("second window's list", &other, cx),
    ];
    let hidden = Watched::new("list of the tab behind", &behind, cx);
    // Any width other than the one now.
    let width = match crate::prefs::user_width(crate::prefs::Col::Size) {
        Some(now) if now < px(300.) => now + px(17.),
        _ => px(123.),
    };
    cx.update(|_, cx| crate::prefs::set_width(crate::prefs::Col::Size, Some(width), cx));
    cx.run_until_parked();
    assert_redrawn(&drawn, "a column's width is dragged");
    assert!(
        hidden.notified(),
        "{}: not notified when a column's width is dragged",
        hidden.name
    );
    cx.update(|_, cx| crate::prefs::set_width(crate::prefs::Col::Size, None, cx));
}

/// An item put on the shelf in one window shows in every window.
#[gpui::test]
fn changing_the_shelf_redraws_every_window(cx: &mut TestAppContext) {
    let (ws, second, cx) = two_windows(cx);
    let views = watch_both(&ws, second, false, cx);
    cx.update(|_, cx| {
        ShelfStore::global(cx).update(cx, |s, cx| {
            s.add([(PathBuf::from(r"C:\a\shelved.txt"), false)], cx);
        });
    });
    cx.run_until_parked();
    assert_redrawn(&views, "the shelf changes");
}

/// A workspace saved in one window shows in every window's sidebar.
#[gpui::test]
fn saving_a_workspace_redraws_every_window(cx: &mut TestAppContext) {
    let (ws, second, cx) = two_windows(cx);
    let views = watch_both(&ws, second, false, cx);
    cx.update(|_, cx| {
        WorkspaceStore::global(cx).update(cx, |s, cx| {
            s.update(
                |w| {
                    let _ = w.save("Redraw", vec![saved_tab(r"C:\a", false)], 0);
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_redrawn(&views, "a workspace is saved");
}
