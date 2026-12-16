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

/// The wheel over Quick Look's stage: `lines` (negative = down), with `modifiers`.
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

/// With the preview pane open, Up and Down in Quick Look over icons step by the columns the grid
/// has beside the pane: the pane keeps its room, so the list behind doesn't reflow wider (#1483).
#[gpui::test]
fn up_and_down_in_quick_look_keep_the_columns_the_pane_leaves(cx: &mut TestAppContext) {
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
    let cols = cols(cx);
    assert!(1 < cols && cols < without, "the pane takes room: {cols}");
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    cx.run_until_parked();
    cx.simulate_keystrokes("down down");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.cursor),
        Some(2 * cols),
        "two rows down"
    );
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
