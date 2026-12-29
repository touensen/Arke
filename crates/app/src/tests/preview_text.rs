// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for text previews of large files: only the lines on screen are laid out, the rest
//! of the file is read once it is scrolled to, and the last line can be reached, wrapped or not.

use std::fmt::Write as _;

use super::kit::{come_to_rest, show_preview_pane};
use super::*;
use crate::explorer::{PreviewBody, take_built_rows_for_test};
use gpui::{point, px};

/// Most line rows a frame of the pane may build: the lines on screen and a few around them. The
/// head alone holds thousands of these lines; all of them were laid out before.
const ON_SCREEN_MAX: usize = 120;

/// `count` lines `line 0000000` up, joined by line breaks (no break after the last).
fn numbered(count: usize) -> String {
    (0..count)
        .map(|n| format!("line {n:07}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Lines in the text preview, and whether the whole file is indexed.
fn text_state(v: &Explorer, cx: &App) -> Option<(usize, bool)> {
    match &v.preview.read(cx).shown()?.body {
        PreviewBody::Text { doc, .. } => Some((doc.count(), doc.indexed_for_test())),
        _ => None,
    }
}

/// Line `ix` of the text preview, once read.
fn line_text(v: &Explorer, cx: &App, ix: usize) -> Option<String> {
    match &v.preview.read(cx).shown()?.body {
        PreviewBody::Text { doc, .. } => doc.line_for_test(ix),
        _ => None,
    }
}

/// `name` with `body` as the only file in `dir`, previewed in the pane.
fn previewed<'a>(
    cx: &'a mut TestAppContext,
    dir: &'static str,
    name: &str,
    body: String,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(dir, vec![file(name, body.len() as u64)]);
    fs.set_content(Path::new(dir).join(name), body.into_bytes());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    show_preview_pane(cx);
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the head", |v, cx| text_state(v, cx).is_some());
    cx.run_until_parked();
    (view, cx)
}

/// Rows built by one more frame.
fn rows_of_a_frame(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> usize {
    take_built_rows_for_test();
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    take_built_rows_for_test()
}

/// Scrolls the pane's text to its end.
fn scroll_to_end(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    view.update(cx, |v, cx| {
        let max = v.preview.read(cx).previewer.scroll.max_offset();
        v.preview
            .read(cx)
            .previewer
            .scroll
            .set_offset(point(px(0.), -max.y));
        cx.notify();
    });
    cx.run_until_parked();
}

/// Scrolls past the head, waits for the index, scrolls to the very end and waits for the last
/// line `last` to be read.
fn reach_the_end(cx: &mut VisualTestContext, view: &Entity<Explorer>, count: usize, last: &str) {
    scroll_to_end(cx, view);
    wait_until_app(cx, view, "the index", |v, cx| {
        text_state(v, cx) == Some((count, true))
    });
    // The frame after the index has the whole file's height to scroll to.
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    scroll_to_end(cx, view);
    let want = last.to_owned();
    wait_until_app(cx, view, "the last line", move |v, cx| {
        line_text(v, cx, count - 1).as_deref() == Some(want.as_str())
    });
    cx.run_until_parked();
}

/// Where line `ix`'s row was drawn in the last frame, if it was.
fn line_bounds(cx: &mut VisualTestContext, ix: usize) -> Option<gpui::Bounds<gpui::Pixels>> {
    // The test context looks selectors up by `&'static str`.
    let selector: &'static str = Box::leak(format!("preview-line-{ix}").into_boxed_str());
    cx.debug_bounds(selector)
}

/// Line `ix` is drawn in the text's frame with its end in view: all of it, or for a wrapped line
/// taller than the frame its last rows, at the bottom.
fn assert_drawn_inside(cx: &mut VisualTestContext, ix: usize) -> gpui::Bounds<gpui::Pixels> {
    let frame = cx.debug_bounds("preview-text").expect("the text is drawn");
    let line = line_bounds(cx, ix).unwrap_or_else(|| panic!("line {ix} is drawn"));
    let tall = line.size.height > frame.size.height;
    assert!(
        line.bottom() <= frame.bottom() + px(1.)
            && line.bottom() > frame.top()
            && (tall || line.top() >= frame.top() - px(1.)),
        "line {ix} at {line:?} ends in {frame:?}"
    );
    line
}

/// #2940: a script in an archive goes on past its head as one on the disk does, and is unpacked
/// once for it, however often blocks of it are read.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_long_file_in_an_archive_is_shown_to_its_end(cx: &mut TestAppContext) {
    const LINES: usize = 8_000;
    const ROOT: &str = "archive://C:/t/pack.zip!";
    let disk = FakeFs::new();
    disk.insert_dir(r"C:\t", vec![file("pack.zip", 900)]);
    let archives = arke_core::archive_fs::fake::FakeArchives::new();
    let body = numbered(LINES).into_bytes();
    let script = Path::new(ROOT).join("app.js");
    archives.insert(ROOT, vec![file("app.js", body.len() as u64)]);
    archives.files().set_content(&script, body);
    let remotes = crate::remote_shell::test_remotes();
    let fs = arke_remote::RoutingFs::new(disk, Arc::clone(&remotes))
        .with_archives(Arc::clone(&archives) as _);
    let services = Services {
        fs: Arc::new(fs),
        shell: Arc::new(FakeShell::default()),
        remotes,
    };
    let (ws, cx) = setup_workspace_services(cx, services, PathBuf::from(ROOT));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(ROOT));
    show_preview_pane(cx);
    view.update(cx, |v, cx| v.select_index(0, cx));
    wait_until_app(cx, &view, "the head", |v, cx| text_state(v, cx).is_some());
    cx.run_until_parked();
    let reads = || archives.files().read_paths().len();
    let head = reads();
    reach_the_end(cx, &view, LINES, "line 0007999");
    assert_drawn_inside(cx, LINES - 1);
    assert_eq!(reads(), head + 1, "unpacked once more, for all of it");
}

/// #951: a JSON file that is one line of 60 KB is as tall as all its rows and scrolls to its end.
#[gpui::test]
fn one_long_line_scrolls_to_its_end(cx: &mut TestAppContext) {
    let body = format!("[{}1]", r#"{"id":12,"name":"cat"},"#.repeat(2_600));
    let (view, cx) = previewed(cx, r"C:\j", "cats.json", body.clone());
    let frame = cx.debug_bounds("preview-text").expect("the text is drawn");
    let line = line_bounds(cx, 0).expect("the line is drawn");
    assert!(
        line.size.height > frame.size.height * 10.,
        "as tall as its rows: {line:?}"
    );
    // The frame after the width is known has the line's height to scroll to.
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    scroll_to_end(cx, &view);
    assert_drawn_inside(cx, 0);
    let text = view.update(cx, |v, cx| line_text(v, cx, 0));
    assert_eq!(text, Some(body));
}

/// #1167: a 214 KB C header that is a few lines and then one array literal on a single line, a
/// byte table with thousands of colored numbers. Previewing it lays out only the rows on screen.
#[gpui::test]
fn a_byte_table_header_lays_out_only_the_rows_on_screen(cx: &mut TestAppContext) {
    let body = format!(
        "#ifndef TABLE_H\n#define TABLE_H\nconst unsigned char table[] PROGMEM =\n{{ {}0x00 }};\n#endif\n",
        "0xFF,".repeat(42_800)
    );
    assert!(body.len() > 214_000);
    let (view, cx) = previewed(cx, r"C:\h", "table.h", body);
    let frame = cx.debug_bounds("preview-text").expect("the text is drawn");
    let line = line_bounds(cx, 3).expect("the long line is drawn");
    assert!(
        line.size.height > frame.size.height * 5.,
        "as tall as its rows: {line:?}"
    );
    let built = rows_of_a_frame(cx, &view);
    assert!(
        built > 0 && built < ON_SCREEN_MAX,
        "{built} rows laid out for one frame"
    );
}

/// A 200,000-line log: only the lines on screen are laid out; scrolled past the head, the file is
/// indexed and its last line can be reached, still laying out only a screenful.
#[gpui::test]
fn a_large_log_lays_out_only_the_lines_on_screen(cx: &mut TestAppContext) {
    const LINES: usize = 200_000;
    let (view, cx) = previewed(cx, r"C:\big", "app.log", numbered(LINES));
    // Only the head is read until the view comes near its end.
    let (head, indexed) = view.update(cx, |v, cx| text_state(v, cx)).expect("text");
    assert!(!indexed);
    assert!(head > 1000 && head < LINES, "{head} lines in the head");
    let built = rows_of_a_frame(cx, &view);
    assert!(
        built > 0 && built < ON_SCREEN_MAX,
        "{built} rows laid out for one frame"
    );
    assert!(line_bounds(cx, 0).is_some());
    assert!(line_bounds(cx, head - 2).is_none());

    reach_the_end(cx, &view, LINES, "line 0199999");
    assert_drawn_inside(cx, LINES - 1);
    let built = rows_of_a_frame(cx, &view);
    assert!(
        built > 0 && built < ON_SCREEN_MAX,
        "{built} rows laid out at the end"
    );
    // A line from the middle of the file, read when scrolled to.
    view.update(cx, |v, cx| {
        let max = v.preview.read(cx).previewer.scroll.max_offset();
        v.preview
            .read(cx)
            .previewer
            .scroll
            .set_offset(point(px(0.), -max.y / 2.));
        cx.notify();
    });
    wait_until_app(cx, &view, "the middle", |v, cx| {
        line_text(v, cx, LINES / 2).as_deref() == Some("line 0100000")
    });
}

/// A table (CSV) doesn't wrap: every row is one line high, even a very long one, and the view
/// scrolls sideways to it. Its last row can be reached like a log's.
#[gpui::test]
fn a_large_table_reaches_its_last_row_unwrapped(cx: &mut TestAppContext) {
    const ROWS: usize = 100_000;
    let mut body = (0..ROWS - 1).fold(String::new(), |mut body, n| {
        let _ = writeln!(body, "{n},a,b");
        body
    });
    let long = "x".repeat(2000);
    body.push_str(&long);
    let (view, cx) = previewed(cx, r"C:\tab", "data.csv", body);
    let built = rows_of_a_frame(cx, &view);
    assert!(built > 0 && built < ON_SCREEN_MAX, "{built} rows");

    reach_the_end(cx, &view, ROWS, &long);
    let last = assert_drawn_inside(cx, ROWS - 1);
    let before = line_bounds(cx, ROWS - 2).expect("the row before is drawn");
    assert_eq!(
        last.size.height, before.size.height,
        "the long row is one line"
    );
    let max = view.update(cx, |v, cx| v.preview.read(cx).previewer.scroll.max_offset());
    assert!(max.x > px(0.), "the long row scrolls sideways: {max:?}");
}

/// Text that isn't a table wraps: a long line takes several rows and nothing scrolls sideways.
/// Its last line is still reached when the lines wrap.
#[gpui::test]
fn long_lines_wrap_in_a_large_text(cx: &mut TestAppContext) {
    const LINES: usize = 20_000;
    let long = "word ".repeat(80);
    let body = (0..LINES)
        .map(|n| {
            if n % 2 == 0 {
                format!("short {n}")
            } else {
                format!("{n} {long}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (view, cx) = previewed(cx, r"C:\wrap", "notes.txt", body);
    let short = line_bounds(cx, 0).expect("line 1 is drawn");
    let wrapped = line_bounds(cx, 1).expect("line 2 is drawn");
    assert!(
        wrapped.size.height > short.size.height * 2.5,
        "the long line wraps: {wrapped:?} vs {short:?}"
    );
    let max = view.update(cx, |v, cx| v.preview.read(cx).previewer.scroll.max_offset());
    assert_eq!(max.x, px(0.), "nothing scrolls sideways");
    let built = rows_of_a_frame(cx, &view);
    assert!(built > 0 && built < ON_SCREEN_MAX, "{built} rows");

    let last = format!("{} {long}", LINES - 1);
    reach_the_end(cx, &view, LINES, &last);
    // The heights the model learned while scrolling may move the end a little: scroll there again
    // once the lines near it have been laid out.
    scroll_to_end(cx, &view);
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    scroll_to_end(cx, &view);
    assert_drawn_inside(cx, LINES - 1);
}

/// Lines that turn out shorter than estimated leave no blank room at the end: the frames that
/// fill it follow by themselves, with nothing else happening.
#[gpui::test]
fn the_end_of_a_text_fills_the_view_by_itself(cx: &mut TestAppContext) {
    const LINES: usize = 400;
    // Estimated from its bytes, of which each of these characters takes two.
    let body = vec!["é".repeat(70); LINES].join("\n");
    let (view, cx) = previewed(cx, r"C:\accents", "notes.txt", body);
    come_to_rest(cx);
    view.update(cx, |v, cx| {
        v.preview.update(cx, |preview, cx| {
            let scroll = &preview.previewer.scroll;
            scroll.set_offset(point(px(0.), -scroll.max_offset().y));
            cx.notify();
        });
    });
    come_to_rest(cx);
    let frame = cx.debug_bounds("preview-text").expect("the text is drawn");
    let last = assert_drawn_inside(cx, LINES - 1);
    assert!(
        last.bottom() > frame.bottom() - last.size.height,
        "the last line {last:?} is at the bottom of {frame:?}"
    );
    let top = (0..LINES)
        .find_map(|ix| line_bounds(cx, ix))
        .expect("lines are drawn");
    assert!(top.top() <= frame.top(), "{top:?} starts below {frame:?}");
}
