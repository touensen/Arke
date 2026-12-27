// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the preview pane and Quick Look.

use super::*;
use crate::explorer::{PreviewBody, PreviewData};

/// The preview pane shows the selection, not the keyboard cursor: once nothing is selected
/// (Esc here), it goes back to its empty state.
#[gpui::test]
fn preview_pane_empties_when_the_selection_is_cleared(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 5), file("b.txt", 5)]);
    fs.set_content(Path::new(r"C:\p\a.txt"), b"hello".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "a.txt previewed", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| p.entry.name.as_ref() == "a.txt")
    });
    cx.simulate_keystrokes("escape");
    wait_until_app(cx, &view, "preview cleared", |v, cx| {
        v.selection.is_empty() && v.preview.read(cx).shown().is_none()
    });
    // The cursor is still on a.txt (arrow keys continue from there); selecting it again brings the
    // preview back.
    cx.simulate_keystrokes("ctrl-space");
    wait_until_app(cx, &view, "a.txt previewed again", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| p.entry.name.as_ref() == "a.txt")
    });
}

/// #1625: a window tool rolls the window up to its title bar, far below the smallest size Arke
/// asks for, and later back down, while the preview shows the file selected by its first `letter`.
/// In Details and Icons, with the details under the preview and with them folded away: the
/// preview's frame, no taller than a part of the window, got less than its least height, and that
/// ended Arke. (A folder is laid out another way.)
fn roll_up_and_down(cx: &mut TestAppContext, letter: &str, ready: fn(&PreviewBody) -> bool) {
    use crate::explorer::ViewMode;
    let picture = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![
            dir("docs"),
            file("art.svg", 120),
            file("notes.txt", 5),
            file("pages.pdf", 100),
        ],
    );
    fs.set_content(Path::new(r"C:\p\art.svg"), picture.to_vec());
    fs.set_content(Path::new(r"C:\p\notes.txt"), b"hello".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    let resize = |cx: &mut VisualTestContext, height: f32| {
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(height)));
        cx.run_until_parked();
    };
    resize(cx, 900.);
    // Through the settings, which the pane follows when anything there is saved.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.preview_pane = true, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(letter);
    wait_until_app(cx, &view, "the preview", |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| ready(&p.body))
    });
    let selected = view.update(cx, |v, _| selected_names(v));
    assert!(selected.len() == 1 && selected[0].starts_with(letter));

    for (keys, mode) in [
        ("ctrl-shift-6", ViewMode::Details),
        ("ctrl-shift-2", ViewMode::Icons),
    ] {
        cx.simulate_keystrokes(keys);
        assert_eq!(view.update(cx, |v, _| v.view_mode), mode);
        for details in ["shown", "folded away"] {
            let frame = |cx: &mut VisualTestContext| {
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                cx.debug_bounds("preview-frame").expect("the frame")
            };
            let before = frame(cx);
            for height in [60., 40., 20., 8., 1., 0.] {
                resize(cx, height);
            }
            resize(cx, 900.);
            assert_eq!(frame(cx), before, "{mode:?}, details {details}");
            assert_eq!(view.update(cx, |v, _| selected_names(v)), selected);
            // Folded away for the second round, back for the next view.
            cx.dispatch_action(crate::explorer::TogglePreviewDetails);
            cx.run_until_parked();
        }
    }
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_window_rolled_up_keeps_its_text_preview(cx: &mut TestAppContext) {
    roll_up_and_down(cx, "n", |body| matches!(body, PreviewBody::Text { .. }));
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_window_rolled_up_keeps_its_picture_preview(cx: &mut TestAppContext) {
    roll_up_and_down(cx, "a", |body| matches!(body, PreviewBody::Image { .. }));
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_window_rolled_up_keeps_its_pdf_preview(cx: &mut TestAppContext) {
    roll_up_and_down(cx, "p", |body| matches!(body, PreviewBody::Pdf(_)));
}

/// Quick Look's buttons: next moves the cursor like ↓ and the card follows; an item without a
/// preview offers Open; Open on a folder enters it and closes Quick Look.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn quick_look_buttons_move_and_open(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\q",
        vec![dir("sub"), file("a.txt", 5), file("b.bin", 4)],
    );
    fs.insert_dir(r"C:\q\sub", vec![file("inner.txt", 1)]);
    fs.set_content(Path::new(r"C:\q\a.txt"), b"hello".to_vec());
    fs.set_content(Path::new(r"C:\q\b.bin"), vec![0, 1, 2, 3]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_keystrokes("down space");
    let previewing = |name: &'static str| {
        move |v: &Explorer, cx: &App| {
            v.preview
                .read(cx)
                .shown()
                .is_some_and(|p| p.entry.name.as_ref() == name)
        }
    };
    wait_until_app(cx, &view, "folder preview", previewing("sub"));
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        cx.run_until_parked();
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} should be drawn"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    };
    click(cx, "ql-next-item");
    wait_until_app(cx, &view, "next item", previewing("a.txt"));
    assert!(
        view.update(cx, |v, _| v.quick_look.open),
        "Quick Look stays open"
    );
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
    // Nothing to show: a large icon and an Open button instead of a blank card.
    click(cx, "ql-next-item");
    wait_until_app(cx, &view, "binary file", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| matches!(p.body, PreviewBody::Nothing))
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-empty-open").is_some());
    cx.simulate_keystrokes("up up");
    wait_until_app(cx, &view, "back on the folder", previewing("sub"));
    click(cx, "ql-open");
    wait_until(cx, &view, "entered", loaded(r"C:\q\sub"));
    assert!(!view.update(cx, |v, _| v.quick_look.open));
}

/// Ctrl+Shift+Enter in Quick Look is its Open with button: the app chooser for the file. On a
/// folder, or with Quick Look closed, it does nothing (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_shift_enter_opens_with_in_quick_look(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q", vec![dir("sub"), file("a.txt", 5)]);
    fs.set_content(Path::new(r"C:\q\a.txt"), b"hello".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    let previewing = |name: &'static str| {
        move |v: &Explorer, cx: &App| {
            v.preview
                .read(cx)
                .shown()
                .is_some_and(|p| p.entry.name.as_ref() == name)
        }
    };

    // Quick Look closed: the key is not for it.
    cx.simulate_keystrokes("down down ctrl-shift-enter");
    // On a folder, which has no Open with button.
    cx.simulate_keystrokes("up space");
    wait_until_app(cx, &view, "sub previewed", previewing("sub"));
    cx.simulate_keystrokes("ctrl-shift-enter");
    // On the file.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "a.txt previewed", previewing("a.txt"));
    cx.simulate_keystrokes("ctrl-shift-enter");
    wait_shell("choose another app", || !shell.chose_app.lock().is_empty());
    cx.run_until_parked();
    assert_eq!(
        *shell.chose_app.lock(),
        [PathBuf::from(r"C:\q\a.txt")],
        "once, from the file in Quick Look"
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn space_opens_quick_look_with_text_preview(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\q",
        vec![file("a.txt", 11), file("b.bin", 4), file("c.md", 14)],
    );
    fs.set_content(Path::new(r"C:\q\a.txt"), b"hello\nworld".to_vec());
    fs.set_content(Path::new(r"C:\q\b.bin"), vec![0, 1, 2, 3]);
    fs.set_content(Path::new(r"C:\q\c.md"), b"# Title\n- item".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_keystrokes("down space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    wait_until_app(cx, &view, "text preview", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(body) if body.text().is_some_and(|t| t.contains("world"))
        )
    });
    // Down to the next item: a binary file has nothing to preview.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "binary file", |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| {
            p.entry.name.as_ref() == "b.bin" && matches!(p.body, PreviewBody::Nothing)
        })
    });
    // Markdown gets its own layout.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "Markdown preview", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Markdown(doc, _)) if matches!(
                doc.blocks.first(),
                Some(arke_core::markdown::Block::Heading { level: 1, text }) if text.text == "Title"
            )
        )
    });
    cx.simulate_keystrokes("up");
    // Esc closes Quick Look first; the selection stays.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["b.bin"]);
    // During type-to-select, space is part of the name.
    cx.simulate_keystrokes("a space");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
}

/// The Markdown preview draws the pictures given by a path inside the file's own folder, and no
/// other (#554): not `..`, not an absolute or network path, not a web address, not a file that
/// isn't there. Those keep showing their description.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn markdown_preview_draws_pictures_from_its_own_folder_only(cx: &mut TestAppContext) {
    let png = |width: u32, height: u32| {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(width, height, image::Rgba([10, 120, 200, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    };
    let markdown = "# Pictures\n\n![logo](img/a.png)\n\n![up](../up.png)\n\n\
        ![abs](C:\\abs.png)\n\n![net](//srv/share/n.png)\n\n![web](https://example.com/w.png)\n\n\
        ![gone](gone.png)\n\n<img src=\"b.png\" alt=\"html picture\">\n";
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q\docs", vec![file("a.md", 300)]);
    fs.set_content(Path::new(r"C:\q\docs\a.md"), markdown.as_bytes().to_vec());
    fs.set_content(Path::new(r"C:\q\docs\img\a.png"), png(8, 6));
    fs.set_content(Path::new(r"C:\q\docs\b.png"), png(4, 4));
    fs.set_content(Path::new(r"C:\q\up.png"), png(4, 4));
    fs.set_content(Path::new(r"C:\abs.png"), png(4, 4));
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q\docs");
    wait_until(cx, &view, "load", loaded(r"C:\q\docs"));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    let pictures = |v: &Explorer, cx: &App| match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Markdown(_, images)) => {
            let mut keys: Vec<_> = images.keys().cloned().collect();
            keys.sort();
            keys
        }
        _ => Vec::new(),
    };
    wait_until_app(cx, &view, "pictures decoded", |v, cx| {
        !pictures(v, cx).is_empty()
    });
    assert_eq!(
        view.update(cx, |v, cx| pictures(v, cx)),
        ["b.png", "img/a.png"]
    );
    // Drawn with the pictures in place (and again in Quick Look).
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.quick_look.open));
}

/// Quick Look owns the wheel while open (the list underneath doesn't scroll), and once it's
/// closed, however that happens, a plain click only selects; it never pops up again.
#[gpui::test]
fn quick_look_owns_the_wheel_and_closes_for_good(cx: &mut TestAppContext) {
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\q", 200);
    fs.insert_many(r"C:\other", 3);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    let over_list = list.origin + point(px(80.), px(100.));
    let wheel = |cx: &mut VisualTestContext| {
        cx.simulate_event(ScrollEvent {
            position: over_list,
            delta: ScrollDelta::Lines(point(0., -5.)),
            ..ScrollEvent::default()
        });
    };
    let scrolled = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.list_scroll_for_test().y);

    // The wheel scrolls the list normally...
    cx.simulate_keystrokes("down");
    wheel(cx);
    assert!(
        scrolled(cx) < px(0.),
        "the wheel should scroll the plain list"
    );
    // ...but not while Quick Look is open.
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    cx.run_until_parked();
    let before = scrolled(cx);
    wheel(cx);
    assert_eq!(scrolled(cx), before, "list scrolled behind Quick Look");

    // Esc closes it; a plain click afterwards only selects.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    let row_h = view.update(cx, |v, _| v.row_height());
    let row = |n: f32| list.origin + point(px(80.), row_h * n);
    cx.simulate_click(row(2.5), Modifiers::default());
    assert!(
        !view.update(cx, |v, _| v.quick_look.open),
        "click reopened Quick Look"
    );

    // Leaving the folder closes it too, rather than hiding it until the next click.
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\other"), NavKind::New, cx);
    });
    wait_until(cx, &view, "other folder", loaded(r"C:\other"));
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    cx.simulate_click(row(0.5), Modifiers::default());
    cx.run_until_parked();
    assert!(
        !view.update(cx, |v, _| v.quick_look.open),
        "click reopened Quick Look"
    );

    // So does switching to another window.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    cx.deactivate_window();
    assert!(!view.update(cx, |v, _| v.quick_look.open));
}

/// A read of the preview lands in the preview alone: it redraws, and the pane around it (its
/// list, toolbar and status row) isn't asked to.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_landing_preview_redraws_only_the_preview(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 5), file("b.txt", 5)]);
    fs.set_content(Path::new(r"C:\p\a.txt"), b"hello".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "a.txt read", |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| {
            p.entry.name.as_ref() == "a.txt" && matches!(p.body, PreviewBody::Text { .. })
        })
    });
    cx.run_until_parked();

    let preview = view.read_with(cx, |v, _| v.preview.clone());
    let pane_notified = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let preview_notified = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let _pane = {
        let count = std::rc::Rc::clone(&pane_notified);
        cx.update(|_, cx| cx.observe(&view, move |_, _| count.set(count.get() + 1)))
    };
    let _preview = {
        let count = std::rc::Rc::clone(&preview_notified);
        cx.update(|_, cx| cx.observe(&preview, move |_, _| count.set(count.get() + 1)))
    };

    view.update(cx, |v, cx| {
        v.preview_landed_for_test(PreviewData::Unreadable("gone".into()), cx);
    });
    // Counted as the update returns, its effects flushed: the folder's own background work (icons,
    // sizes) can still land later on a busy machine and redraw the pane, which isn't the landing.
    assert_eq!(pane_notified.get(), 0, "the pane was asked to redraw");
    cx.run_until_parked();

    assert!(
        preview.read_with(cx, |p, _| p
            .shown()
            .is_some_and(|p| matches!(p.body, PreviewBody::Unreadable(_)))),
        "the read landed"
    );
    assert!(preview_notified.get() >= 1, "the preview redrew");
}
