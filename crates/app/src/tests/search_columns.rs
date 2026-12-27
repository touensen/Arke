// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the search results' columns (`explorer/details.rs`,
//! `explorer/view/list.rs`): the Location column's divider (#624) and how it shortens a long path
//! (#625), and the Modified column cutting its date when narrow (#626).

use gpui::{Modifiers, MouseButton, Pixels, Styled as _, point, px};

use super::*;
use crate::prefs::Col;
use crate::settings::SettingsStore;

/// A folder with long names, so its path outruns the Location column's default width.
const LONG_A: &str = "a_rather_long_folder_name_one";
const LONG_B: &str = "a_rather_long_folder_name_two";
const LONG_C: &str = "a_rather_long_folder_name_three";

/// What the tests select the one hit's cells by.
const LOCATION_CELL: &str = r"location:a_rather_long_folder_name_one\a_rather_long_folder_name_two\a_rather_long_folder_name_three\plan.txt";
const DATE_CELL: &str = r"date:a_rather_long_folder_name_one\a_rather_long_folder_name_two\a_rather_long_folder_name_three\plan.txt";

fn modified() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

/// Opens `C:\s` on `fs`, searches its subfolders for `query` and waits for `count` hits.
fn search<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    query: &str,
    count: usize,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    // Widths are process-wide; start from the defaults.
    cx.update(|cx| {
        for col in [Col::Location, Col::Modified, Col::Size] {
            crate::prefs::set_width(col, None, cx);
        }
    });
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input(query);
    wait_until(cx, &view, "search results", |v| {
        final_hits(v).len() == count
    });
    cx.run_until_parked();
    (view, cx)
}

fn deep_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let a = format!(r"C:\s\{LONG_A}");
    let b = format!(r"{a}\{LONG_B}");
    let c = format!(r"{b}\{LONG_C}");
    fs.insert_dir(r"C:\s", vec![dir(LONG_A)]);
    fs.insert_dir(&a, vec![dir(LONG_B)]);
    fs.insert_dir(&b, vec![dir(LONG_C)]);
    fs.insert_dir(
        &c,
        vec![Entry::new(
            "plan.txt",
            EntryKind::File,
            1,
            Some(modified()),
            0,
        )],
    );
    fs
}

fn near(a: Pixels, b: Pixels) -> bool {
    f32::from(a - b).abs() < 1.
}

/// Dragging the Location header's right edge sizes the column, as it does for Modified and Size:
/// the header, the rows' cells and the saved settings follow, and the width is kept.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_location_column_can_be_resized(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, deep_fs(), "plan", 1);
    let header = cx
        .debug_bounds("search-header-location")
        .expect("the header is drawn");
    let start = crate::prefs::width(Col::Location);
    assert!(near(header.size.width, start), "{header:?} {start:?}");

    // The divider is half a gap past the column's right edge, like the Details columns'.
    let (x, y) = (
        header.right() + crate::theme::s_12() / 2.,
        header.center().y,
    );
    cx.simulate_mouse_down(point(x, y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(x + px(40.), y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(x + px(80.), y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(x + px(80.), y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let wider = crate::prefs::width(Col::Location);
    assert!(near(wider, start + px(80.)), "{start:?} -> {wider:?}");
    let header = cx.debug_bounds("search-header-location").expect("drawn");
    assert!(near(header.size.width, wider), "{header:?}");
    let cell = cx
        .debug_bounds(LOCATION_CELL)
        .expect("the row's Location is drawn");
    assert!(near(cell.size.width, wider), "{cell:?}");
    // Saved with the other columns' widths.
    let saved = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .column_widths
            .get(Col::Location)
    });
    assert_eq!(saved, Some(f32::from(wider).round() as u16));
    drop(view);
    cx.update(|_, cx| crate::prefs::set_width(Col::Location, None, cx));
}

/// A path longer than the column stays inside it and loses its middle, as in Explorer: the
/// start (the drive and the first folders) and the folder the hit is in remain readable, and
/// the column is the width it was given however long the path is.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_long_location_keeps_its_start_and_its_last_folder(cx: &mut TestAppContext) {
    let (_view, cx) = search(cx, deep_fs(), "plan", 1);
    let width = crate::prefs::width(Col::Location);
    let cell = cx
        .debug_bounds(LOCATION_CELL)
        .expect("the row's Location is drawn");
    let path_len = format!(r"{LONG_A}\{LONG_B}\{LONG_C}").len();
    assert!(path_len > 80, "the path must be longer than the column");
    assert!(near(cell.size.width, width), "{cell:?} {width:?}");

    // How the cell cuts the path: from the middle, so neither end is hidden.
    let mut boxed = crate::explorer::location_box(width);
    let style = boxed.style();
    assert!(matches!(
        style.text.text_overflow,
        Some(gpui::TextOverflow::TruncateMiddle(_))
    ));
    assert!(matches!(
        style.text.white_space,
        Some(gpui::WhiteSpace::Nowrap)
    ));
    assert!(matches!(style.overflow.x, Some(gpui::Overflow::Hidden)));
    cx.update(|_, cx| crate::prefs::set_width(Col::Location, None, cx));
}

/// Narrowing the Modified column cuts the date inside it; the cell stays the column's width and
/// clips what doesn't fit, so it can't draw over the next column or the next row.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_narrow_date_column_clips_its_date(cx: &mut TestAppContext) {
    let (view, cx) = search(cx, deep_fs(), "plan", 1);
    let narrow = px(56.);
    cx.update(|_, cx| crate::prefs::set_width(Col::Modified, Some(narrow), cx));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    let cell = cx.debug_bounds(DATE_CELL).expect("the row's date is drawn");
    assert!(near(cell.size.width, narrow), "{cell:?}");
    let header = cx.debug_bounds("search-header-modified").expect("drawn");
    assert!(near(header.size.width, narrow), "{header:?}");
    // The cell ends where its column does.
    assert!(near(cell.right(), header.right()), "{cell:?} {header:?}");

    // The date is longer than the column, and the cell clips it on one line.
    let text = gpui::SharedString::from("2023-11-14 22:13");
    let mut cell = crate::explorer::date_cell(text, narrow);
    let style = cell.style();
    assert!(matches!(style.overflow.x, Some(gpui::Overflow::Hidden)));
    assert!(matches!(
        style.text.white_space,
        Some(gpui::WhiteSpace::Nowrap)
    ));
    assert!(matches!(
        style.text.text_overflow,
        Some(gpui::TextOverflow::Truncate(_))
    ));
    cx.update(|_, cx| crate::prefs::set_width(Col::Modified, None, cx));
}
