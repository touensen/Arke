// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for selecting a preview's text with the mouse and copying it (#273), and for folding
//! the preview pane's details away so the preview takes their room (#180).

use super::*;
use crate::explorer::{PreviewBody, TogglePreviewDetails};
use crate::settings::SettingsStore;
use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point, point, px};

const NOTES: &str = "alpha beta\ngamma delta\nepsilon";

/// A folder holding only `name` with `body`, shown with the preview pane on and `name` selected;
/// waits until its preview is `ready`.
fn previewed<'a>(
    cx: &'a mut TestAppContext,
    shell: Arc<FakeShell>,
    name: &str,
    body: &str,
    ready: fn(&PreviewBody) -> bool,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let dir = r"C:\sel";
    let fs = FakeFs::new();
    fs.insert_dir(dir, vec![file(name, body.len() as u64)]);
    fs.set_content(Path::new(dir).join(name), body.as_bytes().to_vec());
    let (view, cx) = setup(cx, fs, shell, dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.simulate_resize(gpui::size(px(1500.), px(900.)));
    // Through the settings, as the Preview button does: folding the details saves a setting, and
    // the pane follows every settings change (a pane switched on only in its own state would go).
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.preview_pane = true, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the preview", move |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| ready(&p.body))
    });
    cx.run_until_parked();
    (view, cx)
}

fn is_text(body: &PreviewBody) -> bool {
    matches!(body, PreviewBody::Text { .. })
}

fn is_markdown(body: &PreviewBody) -> bool {
    matches!(body, PreviewBody::Markdown(..))
}

/// Where `selector` was drawn in the last frame.
fn drawn(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let id: &'static str = selector.to_owned().leak();
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
}

/// Line `ix` of the text preview's row.
fn line(cx: &mut VisualTestContext, ix: usize) -> Bounds<Pixels> {
    drawn(cx, &format!("preview-line-{ix}"))
}

/// The start of line `ix` (a press on its number lands before its first letter).
fn line_start(cx: &mut VisualTestContext, ix: usize) -> Point<Pixels> {
    let row = line(cx, ix);
    point(row.left() + px(2.), row.center().y)
}

/// Past the end of line `ix`.
fn line_end(cx: &mut VisualTestContext, ix: usize) -> Point<Pixels> {
    let row = line(cx, ix);
    point(row.right() - px(2.), row.center().y)
}

/// Presses the left button at `from`, moves to `to` with it held, and lets go there.
fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(
        point((from.x + to.x) / 2., (from.y + to.y) / 2.),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// What the preview's copy put on the clipboard, once it has.
fn copied(shell: &FakeShell) -> String {
    wait_shell("the text on the clipboard", || {
        shell.clipboard_text.lock().is_some()
    });
    shell.clipboard_text.lock().take().unwrap_or_default()
}

/// Dragging from the start of the first line to the end of the second selects both, and Ctrl+C
/// puts the text on the clipboard (lines ending in CRLF), not the file. Without the change a
/// drag selected nothing and Ctrl+C copied the file.
#[gpui::test]
fn a_drag_over_lines_selects_them_and_ctrl_c_copies_the_text(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = previewed(cx, Arc::clone(&shell), "notes.txt", NOTES, is_text);
    let (from, to) = (line_start(cx, 0), line_end(cx, 1));
    drag(cx, from, to);
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(copied(&shell), "alpha beta\r\ngamma delta");
    assert!(shell.clipboard().is_none(), "no file on the clipboard");

    // Shift+click moves the end of the selection: down to the last line's end.
    let end = line_end(cx, 2);
    cx.simulate_mouse_down(end, MouseButton::Left, Modifiers::shift());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::shift());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(copied(&shell), NOTES.replace('\n', "\r\n"));
}

/// #2693: over the scrollbars at the text's right and along its bottom the pointer is the arrow,
/// not the text's, and it stays that while the thumb is dragged off its track.
#[gpui::test]
fn the_scrollbars_over_text_have_the_arrow(cx: &mut TestAppContext) {
    use super::quick_look::{cursor_at, shown_cursor};
    let row = (0..60).map(|c| format!("column_{c}")).collect::<Vec<_>>();
    let body = vec![row.join(","); 200].join("\n");
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = previewed(cx, shell, "wide.csv", &body, is_text);
    let text = drawn(cx, "pane-text");
    assert_eq!(cursor_at(cx, text.center()), "IBeam", "over the text");
    for off in [px(1.), px(11.)] {
        let right = point(text.right() - off, text.center().y);
        assert_eq!(cursor_at(cx, right), "Arrow", "the bar at the right");
        let bottom = point(text.center().x, text.bottom() - off);
        assert_eq!(cursor_at(cx, bottom), "Arrow", "the bar along the bottom");
    }

    // The thumb is at the top of its track.
    let thumb = point(text.right() - px(4.), text.top() + px(4.));
    cx.simulate_mouse_down(thumb, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(text.center(), MouseButton::Left, Modifiers::none());
    assert_eq!(shown_cursor(cx), "Arrow", "dragged over the text");
    cx.simulate_mouse_up(text.center(), MouseButton::Left, Modifiers::none());
    assert_eq!(cursor_at(cx, text.center()), "IBeam", "let go");
}

/// A double click takes the word under the pointer.
#[gpui::test]
fn a_double_click_selects_a_word(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = previewed(cx, Arc::clone(&shell), "notes.txt", NOTES, is_text);
    let at = line_start(cx, 1);
    for click_count in [1, 2] {
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(copied(&shell), "gamma");
}

/// A press anywhere else in the pane (here the item's name under the preview) drops the
/// selection, so Ctrl+C copies the file again, as it does in the list.
#[gpui::test]
fn a_press_elsewhere_gives_ctrl_c_back_to_the_files(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = previewed(cx, Arc::clone(&shell), "notes.txt", NOTES, is_text);
    let (from, to) = (line_start(cx, 0), line_end(cx, 0));
    drag(cx, from, to);
    let name = drawn(cx, "pane-name").center();
    click(cx, name);
    cx.simulate_keystrokes("ctrl-c");
    wait_shell("the file on the clipboard", || shell.clipboard().is_some());
    assert!(shell.clipboard_text.lock().is_none(), "no text copied");
}

/// A right click on the text opens a menu with Copy (greyed out while nothing is selected) and
/// Select all; Select all then Copy puts the whole text on the clipboard.
#[gpui::test]
fn the_text_menu_selects_all_and_copies(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = previewed(cx, Arc::clone(&shell), "notes.txt", NOTES, is_text);
    let right_click = |cx: &mut VisualTestContext| {
        let at = line_start(cx, 1);
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    };
    right_click(cx);
    assert_eq!(
        menu_labels(&view, cx),
        Some(vec![
            t!("menu.copy").into_owned(),
            t!("menu.select_all").into_owned()
        ])
    );
    assert!(
        !view.update(cx, |v, cx| v.preview.read(cx).has_text_selection()),
        "nothing selected yet"
    );
    run_command(&view, cx, MenuCommand::SelectAllText);
    right_click(cx);
    assert!(
        view.update(cx, |v, cx| v.preview.read(cx).has_text_selection()),
        "the right click keeps the selection"
    );
    run_command(&view, cx, MenuCommand::CopyText);
    assert_eq!(copied(&shell), NOTES.replace('\n', "\r\n"));
}

/// Markdown in Quick Look: a drag from the top of the page to its bottom selects every block's
/// text, which Ctrl+C copies (the keys stay with the list while Quick Look is open).
#[gpui::test]
fn markdown_in_quick_look_can_be_selected_and_copied(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = previewed(
        cx,
        Arc::clone(&shell),
        "readme.md",
        "# Title\n\nSome **bold** text.\n\n- one\n- two\n",
        is_markdown,
    );
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    cx.run_until_parked();
    // Well inside the stage: the card's edges (which the stage runs to on the left and right)
    // are the grips that size it.
    let page = drawn(cx, "ql-text");
    drag(
        cx,
        page.origin + point(px(40.), px(8.)),
        point(page.right() - px(40.), page.bottom() - px(8.)),
    );
    assert!(view.update(cx, |v, _| v.quick_look.open), "still open");
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(copied(&shell), "Title\r\nSome bold text.\r\none\r\ntwo");
    assert!(shell.clipboard().is_none(), "no file on the clipboard");
}

/// A folder of `first` (with [`NOTES`], or a few bytes that are no text in a `.bin`) and `second.txt`, Quick Look open on `first`.
fn looking_at<'a>(
    cx: &'a mut TestAppContext,
    shell: Arc<FakeShell>,
    first: &str,
    ready: fn(&PreviewBody) -> bool,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let content = if Path::new(first).extension().is_some_and(|e| e == "bin") {
        vec![0, 1, 2, 3]
    } else {
        NOTES.as_bytes().to_vec()
    };
    looking_at_content(cx, shell, (first, content), ready)
}

/// [`looking_at`] a file with this content.
fn looking_at_content<'a>(
    cx: &'a mut TestAppContext,
    shell: Arc<FakeShell>,
    (first, content): (&str, Vec<u8>),
    ready: fn(&PreviewBody) -> bool,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let dir = r"C:\sel";
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![file(first, content.len() as u64), file("second.txt", 1)],
    );
    fs.set_content(Path::new(dir).join(first), content);
    let (view, cx) = setup(cx, fs, shell, dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.simulate_resize(gpui::size(px(1500.), px(900.)));
    cx.simulate_keystrokes("down space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    wait_until_app(cx, &view, "the preview", move |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| ready(&p.body))
    });
    cx.run_until_parked();
    (view, cx)
}

/// #2450: Ctrl+A in Quick Look takes the text shown, which Ctrl+C then copies; the list behind
/// keeps its one item selected. Without the change it selected both files.
#[gpui::test]
fn ctrl_a_in_quick_look_selects_the_text(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = looking_at(cx, Arc::clone(&shell), "notes.txt", is_text);
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 1);
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(copied(&shell), NOTES.replace('\n', "\r\n"));
    assert!(shell.clipboard().is_none(), "no file on the clipboard");
}

/// #2450: of a file longer than what was read of it to show, Ctrl+A takes all: many lines, and
/// one line longer than any is shown. It copied the first 64 KB.
#[gpui::test]
fn ctrl_a_in_quick_look_takes_all_of_a_long_file(cx: &mut TestAppContext) {
    let lines: Vec<String> = (0..20_000).map(|n| format!("line {n}")).collect();
    let many = lines.join("\n");
    let shell = Arc::new(FakeShell::default());
    let content = ("log.txt", many.clone().into_bytes());
    let (_view, cx) = looking_at_content(cx, Arc::clone(&shell), content, is_text);
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    assert!(copied(&shell) == many.replace('\n', "\r\n"), "every line");
}

/// See [`ctrl_a_in_quick_look_takes_all_of_a_long_file`].
#[gpui::test]
fn ctrl_a_in_quick_look_takes_all_of_a_long_line(cx: &mut TestAppContext) {
    let one = format!("[{}]", "\"word\",".repeat(30_000));
    let shell = Arc::new(FakeShell::default());
    let content = ("data.json", one.clone().into_bytes());
    let (_view, cx) = looking_at_content(cx, Arc::clone(&shell), content, is_text);
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    assert!(copied(&shell) == one, "the whole line");
}

/// #2450: what Quick Look shows without text leaves Ctrl+A to the list, as before.
#[gpui::test]
fn ctrl_a_in_quick_look_without_text_selects_the_files(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = looking_at(cx, shell, "data.bin", |body| {
        matches!(body, PreviewBody::Nothing)
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 2);
}

/// Ctrl+A with the preview pane selects files, so Ctrl+C then copies them, not the text the
/// pane had selected.
#[gpui::test]
fn selecting_the_files_gives_ctrl_c_back_to_them(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = previewed(cx, Arc::clone(&shell), "notes.txt", NOTES, is_text);
    let (from, to) = (line_start(cx, 0), line_end(cx, 0));
    drag(cx, from, to);
    cx.simulate_keystrokes("ctrl-a ctrl-c");
    wait_shell("the file on the clipboard", || shell.clipboard().is_some());
    assert!(shell.clipboard_text.lock().is_none(), "no text copied");
}

/// The button over the details folds them away: the preview takes their room, the choice is
/// saved, and the command brings them back. Without the change there was no such button.
#[gpui::test]
fn the_details_fold_away_and_the_preview_takes_their_room(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (_view, cx) = previewed(cx, shell, "notes.txt", NOTES, is_text);
    let hidden = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .preview_info_hidden
        })
    };
    assert!(!hidden(cx));
    let frame = drawn(cx, "preview-frame");
    assert!(cx.debug_bounds("pane-info-value-0").is_some());

    let toggle = drawn(cx, "pane-info-toggle").center();
    click(cx, toggle);
    assert!(hidden(cx), "the choice is saved");
    assert!(crate::prefs::preview_info_hidden());
    assert!(
        cx.debug_bounds("pane-info-value-0").is_none(),
        "the details are folded away"
    );
    let tall = drawn(cx, "preview-frame");
    assert!(
        tall.size.height > frame.size.height + px(100.),
        "the preview takes their room: {tall:?} / {frame:?}"
    );
    // The name and the heading with its button stay, inside the window.
    assert!(drawn(cx, "pane-name").bottom() <= px(900.));
    assert!(drawn(cx, "pane-info-toggle").bottom() <= px(900.));

    cx.dispatch_action(TogglePreviewDetails);
    cx.run_until_parked();
    assert!(!hidden(cx));
    assert!(cx.debug_bounds("pane-info-value-0").is_some(), "back again");
    let back = drawn(cx, "preview-frame");
    assert!(
        (back.size.height - frame.size.height).abs() < px(1.),
        "the preview is as tall as before: {back:?} / {frame:?}"
    );
}
