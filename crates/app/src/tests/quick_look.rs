// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for Quick Look's wheel and zoom, its folder list, its arrow keys and its size.

use super::*;
use crate::explorer::{PreviewBody, ViewMode};
use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollEvent, point, px};

fn previewed(v: &Explorer, cx: &App) -> bool {
    v.preview
        .read(cx)
        .shown()
        .is_some_and(|p| !matches!(p.body, PreviewBody::Loading(_)))
}

/// A folder with a long text file and enough other items for the list to scroll.
fn long_text_folder() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let mut entries = vec![file("a.txt", 4000)];
    entries.extend((0..200).map(|i| file(&format!("z{i:03}.bin"), 1)));
    fs.insert_dir(r"C:\q", entries);
    let text = (0..400)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    // Joined as the list joins it: on Linux `C:\q` is a folder name of its own.
    fs.set_content(Path::new(r"C:\q").join("a.txt"), text.into_bytes());
    fs
}

/// Quick Look open on the long text file.
fn long_text(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (view, cx) = setup(
        cx,
        long_text_folder(),
        Arc::new(FakeShell::default()),
        r"C:\q",
    );
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "text previewed", previewed);
    cx.run_until_parked();
    (view, cx)
}

/// The pointer's shape once it is moved to `at` in the test's one window.
pub(super) fn cursor_at(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) -> String {
    cx.simulate_mouse_move(at, None, Modifiers::none());
    shown_cursor(cx)
}

/// The pointer's shape in the test's one window as it is now.
pub(super) fn shown_cursor(cx: &mut VisualTestContext) -> String {
    cx.run_until_parked();
    let state = cx.cx.update(|cx| cx.debug_state());
    state["windows"][0]["cursor_style"]
        .as_str()
        .unwrap_or("none")
        .to_owned()
}

/// #2693: over the text's scrollbar the pointer is the arrow up to the card's edge, and a press
/// there scrolls; the strip that sizes the card starts beside it.
#[gpui::test]
fn the_text_scrollbar_has_the_arrow_up_to_the_cards_edge(cx: &mut TestAppContext) {
    let (view, cx) = long_text(cx);
    let text = cx.debug_bounds("ql-text").expect("the text is drawn");
    let across = |x: gpui::Pixels| point(text.right() - x, text.bottom() - px(20.));
    assert_eq!(cursor_at(cx, across(px(20.))), "IBeam", "over the text");
    for x in [0.5, 4., 11.] {
        assert_eq!(cursor_at(cx, across(px(x))), "Arrow", "{x} from the edge");
    }

    cx.simulate_click(across(px(0.5)), Modifiers::none());
    let offset = view.update(cx, |v, cx| {
        v.preview.read(cx).previewer.look_scroll.offset().y
    });
    assert!(offset < px(0.), "a page down: {offset:?}");

    let grip = cx.debug_bounds("ql-resize-right").expect("the right edge");
    assert!(grip.left() >= text.right(), "{grip:?} beside {text:?}");
    assert_eq!(cursor_at(cx, grip.center()), "ResizeColumn");
    cx.simulate_click(grip.center(), Modifiers::none());
    assert!(
        view.update(cx, |v, _| v.quick_look.open),
        "a click on the edge closes nothing"
    );
}

/// The wheel over Quick Look's stage:`lines` (negative = down), with `modifiers`.
fn wheel(cx: &mut VisualTestContext, lines: f32, modifiers: Modifiers) {
    let center = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look should be drawn")
        .center();
    cx.simulate_event(ScrollEvent {
        position: center,
        delta: ScrollDelta::Lines(point(0., lines)),
        modifiers,
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
}

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

/// The wheel over a text file scrolls it, and only it: the list behind stays put.
#[gpui::test]
fn wheel_scrolls_text_in_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = long_text(cx);
    let list_before = view.update(cx, |v, _| v.list_scroll_for_test().y);
    wheel(cx, -5., Modifiers::none());
    let offset = view.update(cx, |v, cx| {
        v.preview.read(cx).previewer.look_scroll.offset().y
    });
    assert!(offset < px(0.), "the text should scroll, offset {offset:?}");
    assert_eq!(
        view.update(cx, |v, _| v.list_scroll_for_test().y),
        list_before,
        "the list scrolled behind Quick Look"
    );
}

/// Ctrl+wheel makes the text larger (it doesn't scroll it, and the list's icons stay as they
/// are); Ctrl+- and Ctrl+0 step back, and the zoom is dropped when Quick Look closes.
#[gpui::test]
fn ctrl_wheel_zooms_text_in_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = long_text(cx);
    let tall = |cx: &mut VisualTestContext| {
        view.update(cx, |v, cx| {
            v.preview.read(cx).previewer.look_scroll.max_offset().y
        })
    };
    let before = tall(cx);
    let icons = view.update(cx, |v, _| v.icons.size);
    assert!((view.update(cx, |v, cx| v.preview.read(cx).doc_zoom()) - 1.).abs() < f32::EPSILON);

    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    let zoom = view.update(cx, |v, cx| v.preview.read(cx).doc_zoom());
    assert!(zoom > 1.2, "two notches in, zoom {zoom}");
    assert_eq!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .previewer
            .look_scroll
            .offset()
            .y),
        px(0.)
    );
    assert!(tall(cx) > before, "larger text makes the page longer");
    assert_eq!(view.update(cx, |v, _| v.icons.size), icons);
    assert!(cx.debug_bounds("ql-doc-zoom").is_some(), "zoom chip shown");

    cx.simulate_keystrokes("ctrl--");
    assert!(view.update(cx, |v, cx| v.preview.read(cx).doc_zoom()) < zoom);
    cx.simulate_keystrokes("ctrl-0");
    assert!((view.update(cx, |v, cx| v.preview.read(cx).doc_zoom()) - 1.).abs() < f32::EPSILON);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-doc-zoom").is_none(), "no chip at 100%");
    cx.simulate_keystrokes("ctrl-=");
    assert!(view.update(cx, |v, cx| v.preview.read(cx).doc_zoom()) > 1.);

    // Esc and Space still close it; reopened, it starts at 100%.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    assert!((view.update(cx, |v, cx| v.preview.read(cx).doc_zoom()) - 1.).abs() < f32::EPSILON);
    cx.simulate_keystrokes("space");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
}

/// The key repeating while it is held down (what the keyboard sends after its delay).
fn repeat_of(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_event(gpui::KeyDownEvent {
        // With the character the keyboard sends along, as Windows' key messages do.
        keystroke: gpui::Keystroke::parse(key).unwrap().with_simulated_ime(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
}

/// A folder (empty) and files to hold keys over.
fn held_keys_folder() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\q",
        vec![
            dir("sub"),
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\q\sub", Vec::new());
    for name in ["a", "b", "c"] {
        fs.set_content(
            Path::new(r"C:\q").join(format!("{name}.txt")),
            b"x".to_vec(),
        );
    }
    fs
}

/// Holds `key` down over what is selected: the press, then three repeats, and the next press and
/// its repeats (#1801). Only a press opens or closes Quick Look.
fn hold_to_toggle(cx: &mut VisualTestContext, view: &Entity<Explorer>, key: &'static str) {
    let open = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.quick_look.open);
    assert!(!open(cx));
    cx.simulate_keystrokes(key);
    assert!(open(cx), "{key}: the press opens it");
    for _ in 0..3 {
        repeat_of(cx, key);
    }
    assert!(open(cx), "{key}: the repeats don't close it");
    cx.simulate_keystrokes(key);
    assert!(!open(cx), "{key}: the next press closes it at once");
    for _ in 0..3 {
        repeat_of(cx, key);
    }
    assert!(!open(cx), "{key}: the repeats don't open it again");
}

/// #2700: Enter held down opens the file once, and a folder without what is in it then; the next
/// press opens again. Each repeat opened the file, hundreds of times for a held or stuck key.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_held_enter_opens_once(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let fs = held_keys_folder();
    fs.insert_dir(r"C:\q\sub", vec![dir("deeper")]);
    fs.insert_dir(r"C:\q\sub\deeper", Vec::new());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    let file = Path::new(r"C:\q").join("a.txt");
    view.update(cx, |v, cx| v.select_index(1, cx));
    for times in 1..=2 {
        cx.simulate_keystrokes("enter");
        for _ in 0..3 {
            repeat_of(cx, "enter");
        }
        wait_shell("the file opened", || shell.opened.lock().len() >= times);
        cx.run_until_parked();
        assert_eq!(*shell.opened.lock(), vec![file.clone(); times]);
    }

    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the folder", loaded(r"C:\q\sub"));
    view.update(cx, |v, cx| v.select_index(0, cx));
    for _ in 0..3 {
        repeat_of(cx, "enter");
    }
    let here = view.update(cx, |v, _| v.current_path().map(Path::to_path_buf));
    assert_eq!(here.as_deref(), Some(Path::new(r"C:\q\sub")));
}

/// Space held down repeats: only the press itself opens or closes Quick Look, not the repeats
/// after it, over a folder and a file, with the preview pane on or off (#1801). The keyboard
/// reports a repeat as `is_held` (`gpui-pre-windows` `handle_keydown_msg`, bit 30 of the key
/// message's `lParam`), and the window tells it to the handler of the command.
#[gpui::test]
fn a_held_space_toggles_quick_look_once(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        held_keys_folder(),
        Arc::new(FakeShell::default()),
        r"C:\q",
    );
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    for pane in [false, true] {
        view.update(cx, |v, cx| {
            v.display.preview_pane = pane;
            cx.notify();
        });
        for row in [0, 1] {
            view.update(cx, |v, cx| v.select_index(row, cx));
            hold_to_toggle(cx, &view, "space");
        }
    }
}

/// With a Chinese input method on, Space isn't a key event: the method takes the key and hands the
/// list a " " as text, after a key message the window knows to be a repeat or not. A repeat is not a
/// new press (#1801).
#[gpui::test]
fn a_held_space_an_input_method_took_is_one_press(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        held_keys_folder(),
        Arc::new(FakeShell::default()),
        r"C:\q",
    );
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    view.update(cx, |v, cx| v.select_index(1, cx));
    let open = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.quick_look.open);
    cx.simulate_input_method_text(" ", false);
    assert!(open(cx), "the press opens it");
    for _ in 0..3 {
        cx.simulate_input_method_text(" ", true);
    }
    assert!(open(cx), "the repeats don't close it");
    cx.simulate_input_method_text(" ", false);
    assert!(!open(cx), "the next press closes it");
    for _ in 0..3 {
        cx.simulate_input_method_text(" ", true);
    }
    assert!(!open(cx), "the repeats don't open it again");
}

/// Run from the command list or a menu there is no key, so nothing is a repeat.
#[gpui::test]
fn quick_look_from_the_command_list_toggles(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        held_keys_folder(),
        Arc::new(FakeShell::default()),
        r"C:\q",
    );
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    view.update(cx, |v, cx| v.select_index(1, cx));
    let open = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.quick_look.open);
    cx.dispatch_action(crate::explorer::SpacePreview);
    cx.run_until_parked();
    assert!(open(cx), "the command opens it");
    // After a held key, too: the repeat's state is gone with its dispatch.
    // (A key that does nothing: a letter would be typed ahead, and Space with it.)
    repeat_of(cx, "f9");
    cx.dispatch_action(crate::explorer::SpacePreview);
    cx.run_until_parked();
    assert!(!open(cx), "and closes it");
}

/// The command on another key: that key held is no different.
#[gpui::test]
fn a_held_key_of_the_command_toggles_it_once_whichever_key_it_is(cx: &mut TestAppContext) {
    let (ws, cx) = setup_workspace(cx, held_keys_folder(), r"C:\q");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.shortcuts
                        .insert("quick_look".to_owned(), vec!["f3".to_owned()]);
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    view.update(cx, |v, cx| v.select_index(1, cx));
    hold_to_toggle(cx, &view, "f3");
}

/// With Quick Look on another key, Space selects as in File Explorer: the first item, or the one
/// the keyboard was on (#2327). In a name being typed it stays a letter.
#[gpui::test]
fn space_selects_once_quick_look_has_another_key(cx: &mut TestAppContext) {
    let fs = held_keys_folder();
    fs.add_file(Path::new(r"C:\q"), "b two.txt", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\q");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            let keys = vec!["f3".to_owned()];
            s.update(
                |st| drop(st.shortcuts.insert("quick_look".to_owned(), keys)),
                cx,
            );
        });
    });
    cx.run_until_parked();
    let selected = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    assert!(selected(cx).is_empty());
    cx.simulate_keystrokes("space");
    assert_eq!(selected(cx), ["sub"]);
    cx.simulate_keystrokes("down escape");
    assert!(selected(cx).is_empty());
    cx.simulate_keystrokes("space");
    assert_eq!(selected(cx), ["a.txt"], "where the keyboard was");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    cx.simulate_keystrokes("b space t");
    assert_eq!(selected(cx), ["b two.txt"]);
}

/// Arrow keys held in Quick Look still step through the files, one for each repeat.
#[gpui::test]
fn held_arrows_still_step_through_the_files_in_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = setup(
        cx,
        held_keys_folder(),
        Arc::new(FakeShell::default()),
        r"C:\q",
    );
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    view.update(cx, |v, cx| v.select_index(1, cx));
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    repeat_of(cx, "down");
    repeat_of(cx, "down");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(3));
    assert!(view.update(cx, |v, _| v.quick_look.open));
}

/// Page and page count of the PDF on screen.
fn pdf_page(v: &Explorer, cx: &App) -> Option<u32> {
    match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Pdf(view)) if view.render.pages == 5 => Some(view.page),
        _ => None,
    }
}

/// On a PDF the wheel turns pages; zoomed in, it first scrolls the page, then turns to the next
/// one at its top.
#[gpui::test]
fn wheel_turns_pdf_pages_after_scrolling_them(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "page 0", |v, cx| pdf_page(v, cx) == Some(0));
    cx.run_until_parked();

    wheel(cx, -3., Modifiers::none());
    wait_until_app(cx, &view, "page 1", |v, cx| pdf_page(v, cx) == Some(1));
    wheel(cx, 3., Modifiers::none());
    wait_until_app(cx, &view, "back to page 0", |v, cx| {
        pdf_page(v, cx) == Some(0)
    });

    // Zoomed in, the page is taller than the stage and is rendered for the larger box.
    let fitted = shell
        .pdf_renders
        .lock()
        .last()
        .map(|r| r.2)
        .expect("rendered");
    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    // The larger render runs in the background.
    let rendered_larger = || {
        shell
            .pdf_renders
            .lock()
            .last()
            .is_some_and(|r| r.2.1 > fitted.1)
    };
    wait_until(cx, &view, "zoomed page rendered larger", |_| {
        rendered_larger()
    });
    assert_eq!(view.update(cx, |v, cx| pdf_page(v, cx)), Some(0));
    assert!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .previewer
            .look_scroll
            .max_offset()
            .y)
            > px(0.)
    );

    wheel(cx, -1., Modifiers::none());
    assert!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .previewer
            .look_scroll
            .offset()
            .y)
            < px(0.),
        "the first notch scrolls the page"
    );
    assert_eq!(view.update(cx, |v, cx| pdf_page(v, cx)), Some(0));
    // Stop once the turn is asked for: the page renders in the background, and more notches
    // before it lands would scroll the new page.
    let turning_to = |v: &Explorer, cx: &App| match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Pdf(view)) => Some(view.turning_to()),
        _ => None,
    };
    for _ in 0..60 {
        if view.update(cx, |v, cx| turning_to(v, cx)) == Some(1) {
            break;
        }
        wheel(cx, -3., Modifiers::none());
    }
    wait_until_app(cx, &view, "page 1 after scrolling", |v, cx| {
        pdf_page(v, cx) == Some(1)
    });
    assert_eq!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .previewer
            .look_scroll
            .offset()
            .y),
        px(0.),
        "the next page starts at its top"
    );
}

/// The item list of a folder Quick Look shows is clickable, as the preview pane's is: a click
/// closes Quick Look, enters the folder and selects the item.
#[gpui::test]
fn clicking_an_item_of_a_folder_in_quick_look_enters_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q", vec![dir("sub"), file("a.txt", 5)]);
    let sub = Path::new(r"C:\q").join("sub");
    fs.insert_dir(&sub, vec![file("one.txt", 1), file("two.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "the folder's items", |v, cx| {
        v.preview.read(cx).shown().is_some_and(
            |p| matches!(&p.body, PreviewBody::Folder { entries, .. } if entries.len() == 2),
        )
    });
    cx.run_until_parked();
    let row = cx
        .debug_bounds("preview-row-1")
        .expect("the second item is drawn in Quick Look");
    cx.simulate_click(row.center(), Modifiers::none());
    wait_until(
        cx,
        &view,
        "entered",
        loaded(sub.to_str().expect("a UTF-8 path")),
    );
    assert!(
        !view.update(cx, |v, _| v.quick_look.open),
        "Quick Look closed"
    );
    wait_until(cx, &view, "the item is selected", |v| {
        selected_names(v) == ["two.txt"]
    });
}

/// Stepping to the next picture in Quick Look keeps the one shown on the stage while the next
/// loads, instead of a blank stage between them (#1184); once it takes longer than a moment, the
/// placeholder shows, and the next picture once it is in.
#[gpui::test]
fn the_picture_stays_while_the_next_one_loads(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let png = png_bytes(40, 30);
    fs.insert_dir(
        r"C:\q",
        vec![
            file("a.png", png.len() as u64),
            file("b.png", png.len() as u64),
        ],
    );
    // Joined, not written out: the items' paths as the folder's listing makes them everywhere.
    for name in ["a", "b"] {
        fs.set_content(Path::new(r"C:\q").join(format!("{name}.png")), png.clone());
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "a.png previewed", previewed);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-image").is_some(), "a.png on the stage");
    let b = Path::new(r"C:\q").join("b.png");
    let b = b.as_path();
    fs.hang(b);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    let loading = view.update(cx, |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| p.path == b && matches!(p.body, PreviewBody::Loading(_)))
    });
    assert!(loading, "b.png is loading");
    assert!(
        cx.debug_bounds("ql-image").is_some(),
        "a.png stays on the stage meanwhile"
    );
    fs.release(b);
    wait_until_app(cx, &view, "b.png previewed", previewed);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-image").is_some(), "b.png on the stage");
}

/// In Quick Look Left and Right go to the previous and next item in every view, as in Windows
/// Photos, also where they do nothing in the list (Details) or move by a column (icons); the card
/// stays open on the new item (#546).
#[gpui::test]
fn left_and_right_step_through_the_items_in_quick_look(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\q",
        vec![
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
            file("d.txt", 1),
        ],
    );
    for name in ["a", "b", "c", "d"] {
        fs.set_content(Path::new(&format!(r"C:\q\{name}.txt")), b"x".to_vec());
    }
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let cursor = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_name(v));

    // Details: the arrows did nothing sideways there before.
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &view, "a.txt previewed", previewed);
    assert_eq!(cursor(cx).as_deref(), Some("a.txt"));
    cx.simulate_keystrokes("right");
    assert_eq!(cursor(cx).as_deref(), Some("b.txt"));
    cx.simulate_keystrokes("right left left left");
    assert_eq!(cursor(cx).as_deref(), Some("a.txt"), "stops at the first");
    assert!(view.update(cx, |v, _| v.quick_look.open));

    // Icons: Left and Right step one item.
    cx.simulate_keystrokes("escape");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::Icons, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    cx.simulate_keystrokes("right right");
    assert_eq!(cursor(cx).as_deref(), Some("c.txt"));
    cx.simulate_keystrokes("left");
    assert_eq!(cursor(cx).as_deref(), Some("b.txt"));
    assert!(view.update(cx, |v, _| v.quick_look.open));
}

/// Up and Down in Quick Look over icons go to the previous and next item too: the rows of the grid
/// can't be seen behind it (#2774). The preview pane keeps its room meanwhile, so the list behind
/// doesn't reflow wider (#1483).
#[gpui::test]
fn up_and_down_in_quick_look_step_through_the_icons(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\many", 300);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\many");
    wait_until(cx, &view, "load", loaded(r"C:\many"));
    cx.simulate_resize(gpui::size(px(1400.), px(800.)));
    cx.simulate_keystrokes("ctrl-shift-3");
    // The columns are measured as the grid is drawn: a frame first, so neither count is the one
    // from before the change.
    let cols = |cx: &mut VisualTestContext| {
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        view.update(cx, |v, _| v.measured.grid_cols)
    };
    let without = cols(cx);
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    let beside = cols(cx);
    assert!(
        1 < beside && beside < without,
        "the pane takes room: {beside}"
    );
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    cx.run_until_parked();
    cx.simulate_keystrokes("down down down up");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(2), "item by item");
    assert_eq!(cols(cx), beside, "the pane keeps its room");
    // Closed, they go by rows again.
    cx.simulate_keystrokes("escape");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(2 + beside));
}

fn saved_look(cx: &mut VisualTestContext) -> (Option<u16>, Option<u16>) {
    cx.update(|_, cx| {
        let settings = &crate::settings::SettingsStore::global(cx).read(cx).settings;
        (settings.look_width, settings.look_height)
    })
}

/// Dragging a side edge of the Quick Look card sizes it (kept between the smallest card and the
/// window), the size is saved, and a double click on the edge gives the automatic width back.
#[gpui::test]
fn the_quick_look_card_is_sized_by_its_edges(cx: &mut TestAppContext) {
    let (_view, cx) = long_text(cx);
    let stage_w = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.debug_bounds("ql-stage")
            .expect("Quick Look should be drawn")
            .size
            .width
    };
    let drag = |cx: &mut VisualTestContext, dx: f32| {
        let at = cx
            .debug_bounds("ql-resize-right")
            .expect("the right edge is drawn")
            .center();
        let to = |by: f32| at + point(px(by), px(0.));
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to(dx / 2.), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to(dx), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(to(dx), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    };
    assert_eq!(crate::prefs::look_size(), (None, None));
    let before = stage_w(cx);

    // The edge follows the pointer: 60 px in makes the centered card 120 px narrower.
    drag(cx, -60.);
    let after = stage_w(cx);
    assert!(
        (before - after - px(120.)).abs() < px(2.),
        "the card follows the edge: {before:?} -> {after:?}"
    );
    assert_eq!(
        crate::prefs::look_size().1,
        None,
        "the height stays automatic"
    );
    assert!(saved_look(cx).0.is_some(), "saved on release");
    assert_eq!(saved_look(cx).1, None);

    // Dragged far in, it stops at the smallest card.
    drag(cx, -5000.);
    assert!((stage_w(cx) - crate::theme::scaled_px(360.)).abs() < px(1.));

    // A double click on the edge puts the width back to automatic, in the settings too.
    let at = cx
        .debug_bounds("ql-resize-right")
        .expect("the right edge is drawn")
        .center();
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
    assert_eq!(crate::prefs::look_size(), (None, None));
    assert_eq!(saved_look(cx), (None, None));
    assert!(
        (stage_w(cx) - before).abs() < px(2.),
        "back to the first width"
    );
}

/// A split tab with Quick Look open on the left side's long text file, and a point on the card
/// that lies over the right side's list (the veil and the card cover both sides).
fn look_over_the_other_side(
    cx: &mut TestAppContext,
) -> (
    Entity<Explorer>,
    Entity<Explorer>,
    gpui::Point<gpui::Pixels>,
    &mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 4000)]);
    let text = (0..400)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs.set_content(Path::new(r"C:\a").join("a.txt"), text.into_bytes());
    fs.insert_many(r"C:\b", 200);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    cx.simulate_resize(gpui::size(px(1400.), px(800.)));
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    let (left, right) = super::tabs::split_to(&ws, cx, r"C:\b");
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    cx.simulate_keystrokes("down space");
    wait_until_app(cx, &left, "text previewed", previewed);
    cx.run_until_parked();
    assert!(left.update(cx, |v, _| v.quick_look.open));
    let stage = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look should be drawn");
    let list = right.update(cx, |v, _| v.list_bounds_for_test());
    let over = stage.intersect(&list);
    assert!(
        over.size.width > px(40.) && over.size.height > px(40.),
        "the card {stage:?} should cover the right side's list {list:?}"
    );
    (left, right, over.center(), cx)
}

/// What the right side's list shows: its view and icon size.
fn look_of(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
) -> (ViewMode, crate::explorer::IconSize) {
    view.update(cx, |v, _| (v.view_mode, v.icons.size))
}

/// Ctrl+wheel over the part of Quick Look that lies over the other side zooms what Quick Look
/// shows, as over its own side, and not the other side's list behind it (#1802).
#[gpui::test]
fn ctrl_wheel_over_the_other_side_zooms_quick_look(cx: &mut TestAppContext) {
    let (left, right, at, cx) = look_over_the_other_side(cx);
    let before = look_of(&right, cx);
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(0., 3.)),
        modifiers: ctrl(),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    assert_eq!(
        look_of(&right, cx),
        before,
        "the other side's list was zoomed behind Quick Look"
    );
    assert!(
        view_zoom(&left, cx) > 1.,
        "Quick Look's text should have been zoomed"
    );
}

fn view_zoom(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> f32 {
    view.update(cx, |v, cx| v.preview.read(cx).doc_zoom())
}

/// The plain wheel over the same part scrolls Quick Look's text and not the other side's list.
#[gpui::test]
fn wheel_over_the_other_side_scrolls_quick_look(cx: &mut TestAppContext) {
    let (left, right, at, cx) = look_over_the_other_side(cx);
    let list_before = right.update(cx, |v, _| v.list_scroll_for_test().y);
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(0., -5.)),
        modifiers: Modifiers::none(),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    assert_eq!(
        right.update(cx, |v, _| v.list_scroll_for_test().y),
        list_before,
        "the other side's list scrolled behind Quick Look"
    );
    let offset = left.update(cx, |v, cx| {
        v.preview.read(cx).previewer.look_scroll.offset().y
    });
    assert!(offset < px(0.), "the text should scroll, offset {offset:?}");
}

/// A touchpad pinch over the same part doesn't size the other side's list either.
#[gpui::test]
fn pinch_over_the_other_side_leaves_its_list_alone(cx: &mut TestAppContext) {
    let (_left, right, at, cx) = look_over_the_other_side(cx);
    let before = look_of(&right, cx);
    cx.simulate_event(gpui::PinchEvent {
        position: at,
        delta: 0.5,
        modifiers: Modifiers::none(),
        phase: gpui::TouchPhase::Started,
    });
    cx.run_until_parked();
    assert_eq!(
        look_of(&right, cx),
        before,
        "the other side's list was sized behind Quick Look"
    );
}

/// Quick Look on the item `keys` reaches in a folder of `names` (small text files).
fn look_in<'a>(
    cx: &'a mut TestAppContext,
    names: &[&str],
    keys: &str,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q", names.iter().map(|n| file(n, 4)).collect());
    for name in names {
        fs.set_content(Path::new(r"C:\q").join(name), b"text".to_vec());
    }
    // Deletes take the files out of the fake drive, as Windows would.
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, fs, shell, r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes(keys);
    wait_until_app(cx, &view, "previewed", previewed);
    cx.run_until_parked();
    (view, cx)
}

/// Delete in Quick Look always goes on to the next item: the one after the deleted one, the one
/// before it when it was the last, and it closes only when nothing is left.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn delete_in_quick_look_moves_to_the_next_item(cx: &mut TestAppContext) {
    let (view, cx) = look_in(cx, &["a.txt", "b.txt", "c.txt"], "down down space");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["b.txt"]);
    cx.simulate_keystrokes("delete");
    wait_until(cx, &view, "c is selected", |v| {
        selected_names(v) == ["c.txt"]
    });
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.quick_look.open), "stays open");
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn delete_of_the_last_item_in_quick_look_shows_the_previous_one(cx: &mut TestAppContext) {
    let (view, cx) = look_in(cx, &["a.txt", "b.txt", "c.txt"], "down down down space");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["c.txt"]);
    cx.simulate_keystrokes("delete");
    wait_until(cx, &view, "b is selected", |v| {
        selected_names(v) == ["b.txt"]
    });
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.quick_look.open), "stays open");
}

/// The deleted file can leave the list before the delete reports it is done (the watcher is
/// first): Quick Look still goes on to the next item and stays open, the delete held back here
/// until it has.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn quick_look_goes_on_when_the_list_loses_the_file_before_the_delete_ends(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names = ["a.txt", "b.txt", "c.txt"];
    fs.insert_dir(r"C:\q", names.iter().map(|n| file(n, 4)).collect());
    for name in names {
        fs.set_content(Path::new(r"C:\q").join(name), b"text".to_vec());
    }
    let shell = Arc::new(FakeShell::default());
    let (release, held) = flume::bounded::<()>(1);
    let gone = Arc::clone(&fs);
    *shell.on_op.lock() = Some(Box::new(move |op| {
        if let FileOp::Delete { paths, .. } = op {
            for p in paths {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap();
                gone.remove(p.parent().unwrap(), name);
                gone.emit_changed(p.parent().unwrap(), &[name]);
            }
            // The operation is not over until the test says so.
            let _ = held.recv();
        }
    }));
    let (view, cx) = setup(cx, fs, shell, r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down down space");
    wait_until_app(cx, &view, "previewed", previewed);
    cx.simulate_keystrokes("delete");
    wait_until(cx, &view, "c is selected", |v| {
        selected_names(v) == ["c.txt"]
    });
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.quick_look.open), "stays open");
    let _ = release.send(());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["c.txt"]);
    assert!(view.update(cx, |v, _| v.quick_look.open), "stays open");
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn delete_of_the_only_item_closes_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = look_in(cx, &["a.txt"], "down space");
    cx.simulate_keystrokes("delete");
    wait_until(cx, &view, "Quick Look closed", |v| !v.quick_look.open);
}
