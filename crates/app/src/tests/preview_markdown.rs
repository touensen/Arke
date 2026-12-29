// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for previews of long Markdown files: all of the document can be scrolled to, only
//! what is on screen is laid out, the rest of the file and the pictures are read as they come
//! into view, and copying everything copies all of the file.

use std::fmt::Write as _;

use super::kit::show_preview_pane;
use super::*;
use crate::explorer::{PreviewBody, take_built_rows_for_test};
use gpui::{point, px};

/// Most rows a frame of the pane may build: the screen's, and as much above and below it.
const A_FRAME_MAX: usize = 200;

/// Rows of the document so far, and whether that is the whole file.
fn rows(v: &Explorer, cx: &App) -> Option<(usize, bool)> {
    match &v.preview.read(cx).shown()?.body {
        PreviewBody::Markdown(view) => Some(view.rows_for_test()),
        _ => None,
    }
}

/// The document's text so far.
fn text(v: &Explorer, cx: &App) -> String {
    match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Markdown(view)) => view.text_for_test(),
        _ => String::new(),
    }
}

/// `body` as `C:\md\a.md`, with `pictures` beside it, previewed in the pane.
fn previewed<'a>(
    cx: &'a mut TestAppContext,
    shell: Arc<FakeShell>,
    body: String,
    pictures: &[(&str, Vec<u8>)],
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let dir = r"C:\md";
    let fs = FakeFs::new();
    fs.insert_dir(dir, vec![file("a.md", body.len() as u64)]);
    fs.set_content(Path::new(dir).join("a.md"), body.into_bytes());
    for (name, bytes) in pictures {
        fs.set_content(Path::new(dir).join(name), bytes.clone());
    }
    let (view, cx) = setup(cx, fs, shell, dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.simulate_resize(gpui::size(px(1500.), px(900.)));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the head", |v, cx| rows(v, cx).is_some());
    frame(cx, &view);
    (view, cx)
}

/// Draws a frame; returns how many rows it built.
fn frame(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> usize {
    cx.run_until_parked();
    take_built_rows_for_test();
    view.update(cx, |v, cx| {
        v.preview.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    take_built_rows_for_test()
}

fn scroll_to(cx: &mut VisualTestContext, view: &Entity<Explorer>, part: f32) {
    view.update(cx, |v, cx| {
        let scroll = &v.preview.read(cx).previewer.scroll;
        let max = scroll.max_offset().y;
        scroll.set_offset(point(px(0.), -max * part));
    });
    frame(cx, view);
}

/// Scrolls to the very end, past what is only read once it comes near.
fn reach_the_end(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    scroll_to(cx, view, 1.);
    wait_until_app(cx, view, "the whole file", |v, cx| {
        rows(v, cx).is_some_and(|(_, whole)| whole)
    });
    // The heights at the end are estimates until they have been on screen.
    for _ in 0..4 {
        frame(cx, view);
        scroll_to(cx, view, 1.);
    }
}

/// Where row `ix` was drawn in the last frame, if it was.
fn row_bounds(cx: &mut VisualTestContext, ix: usize) -> Option<gpui::Bounds<gpui::Pixels>> {
    // The test context looks selectors up by `&'static str`.
    let selector: &'static str = Box::leak(format!("md-row-{ix}").into_boxed_str());
    cx.debug_bounds(selector)
}

/// The last row is drawn, ending at the bottom of the pane's text.
fn assert_at_the_end(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    let (count, _) = view.update(cx, |v, cx| rows(v, cx)).expect("Markdown");
    let pane = cx.debug_bounds("pane-text").expect("the text is drawn");
    let last = row_bounds(cx, count - 1).expect("the last row is drawn");
    assert!(
        last.bottom() <= pane.bottom() && last.bottom() > pane.bottom() - px(40.),
        "{last:?} ends {pane:?}"
    );
}

/// A document far longer than its head (64 KB) and than the 400 lines there were before: one
/// scroll to the end reads the rest, the end is reached, and each frame builds only the rows
/// around the screen.
#[gpui::test]
fn a_long_document_is_shown_to_its_end(cx: &mut TestAppContext) {
    let mut body = String::new();
    for n in 0..4_000 {
        let _ = write!(
            body,
            "## Part {n}\n\nSome *text* of part {n}, `code` too.\n\n"
        );
    }
    body.push_str("The very end.\n");
    let (view, cx) = previewed(cx, Arc::new(FakeShell::default()), body, &[]);
    let (head, whole) = view.update(cx, |v, cx| rows(v, cx)).expect("Markdown");
    assert!(!whole, "the rest isn't read before it is near");
    assert!((1_000..8_000).contains(&head), "{head} rows in the head");
    let built = frame(cx, &view);
    assert!((1..A_FRAME_MAX).contains(&built), "{built} rows at the top");

    reach_the_end(cx, &view);
    assert_eq!(view.update(cx, |v, cx| rows(v, cx)), Some((8_001, true)));
    assert_at_the_end(cx, &view);
    let built = frame(cx, &view);
    assert!((1..A_FRAME_MAX).contains(&built), "{built} rows at the end");
    assert!(view.update(cx, |v, cx| text(v, cx).ends_with("\r\nThe very end.")));
}

/// One list, one table and one code block that are each longer than many screens are laid out a
/// part at a time too.
#[gpui::test]
fn one_huge_block_lays_out_only_what_is_on_screen(cx: &mut TestAppContext) {
    let list = (0..6_000).fold(String::new(), |mut text, n| {
        let _ = writeln!(text, "- item {n}\n  - below it");
        text
    });
    let table = (0..6_000).fold(String::from("| a | b |\n|---|---|\n"), |mut text, n| {
        let _ = writeln!(text, "| {n} | cell |");
        text
    });
    let code = format!("```rust\n{}```\n", "let a = 1;\n".repeat(20_000));
    for body in [list, table, code] {
        let (view, cx) = previewed(cx, Arc::new(FakeShell::default()), body, &[]);
        reach_the_end(cx, &view);
        assert_at_the_end(cx, &view);
        let built = frame(cx, &view);
        assert!((1..A_FRAME_MAX).contains(&built), "{built} rows in a frame");
    }
}

/// What is on screen stays where it is while the parts above it, laid out for the first time as
/// they are scrolled back to, turn out taller or shorter than estimated.
#[gpui::test]
fn scrolling_back_up_does_not_jump(cx: &mut TestAppContext) {
    let mut body = String::new();
    for n in 0..600 {
        let _ = write!(body, "# {n}\n\n{}\n\n", "wide words ".repeat(n % 40));
    }
    let (view, cx) = previewed(cx, Arc::new(FakeShell::default()), body, &[]);
    reach_the_end(cx, &view);
    let count = view.update(cx, |v, cx| rows(v, cx)).expect("Markdown").0;
    for _ in 0..30 {
        let pane = cx.debug_bounds("pane-text").expect("the text is drawn");
        let (ix, before) = (0..count)
            .find_map(|ix| {
                let row = row_bounds(cx, ix)?;
                (row.bottom() > pane.top()).then_some((ix, row.top()))
            })
            .expect("a row on screen");
        view.update(cx, |v, cx| {
            let scroll = &v.preview.read(cx).previewer.scroll;
            scroll.set_offset(scroll.offset() + point(px(0.), px(150.)));
        });
        frame(cx, &view);
        frame(cx, &view);
        let after = row_bounds(cx, ix).expect("still drawn").top();
        assert!(
            (after - before - px(150.)).abs() < px(2.),
            "row {ix} went from {before} to {after}"
        );
    }
}

/// Select all, then Copy, puts all of a long file's text on the clipboard, though only its head
/// was read for the preview.
#[gpui::test]
fn copying_everything_copies_past_what_was_read(cx: &mut TestAppContext) {
    let words: Vec<String> = (0..20_000).map(|n| format!("paragraph {n}")).collect();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = previewed(cx, Arc::clone(&shell), words.join("\n\n"), &[]);
    // In Quick Look, Ctrl+A is the text's.
    cx.simulate_keystrokes("space ctrl-a");
    cx.simulate_keystrokes("ctrl-c");
    wait_shell("the text on the clipboard", || {
        shell.clipboard_text.lock().is_some()
    });
    let copied = shell.clipboard_text.lock().take().unwrap_or_default();
    assert_eq!(copied, words.join("\r\n"));
    let whole = view.update(cx, |v, cx| rows(v, cx)).is_some_and(|r| r.1);
    assert!(!whole, "copying doesn't change what is shown");
}

/// A picture is read once its place comes into view, not with the text: a document with hundreds
/// of them opens as fast as one without.
#[gpui::test]
fn pictures_are_read_as_they_come_into_view(cx: &mut TestAppContext) {
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(8, 6, image::Rgba([10, 120, 200, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let body = format!(
        "![first](first.png)\n\n{}![last](last.png)\n",
        "words\n\n".repeat(400)
    );
    let pictures = [("first.png", png.clone()), ("last.png", png)];
    let (view, cx) = previewed(cx, Arc::new(FakeShell::default()), body, &pictures);
    let shown = |v: &Explorer, cx: &App| match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Markdown(view)) => view.pictures_for_test(),
        _ => Vec::new(),
    };
    wait_until_app(cx, &view, "the first picture", |v, cx| {
        shown(v, cx) == ["first.png"]
    });
    reach_the_end(cx, &view);
    wait_until_app(cx, &view, "the last picture", |v, cx| {
        shown(v, cx) == ["first.png", "last.png"]
    });
}
