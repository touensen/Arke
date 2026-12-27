// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the Details header and columns (`explorer/details.rs`): multi-key sorting,
//! reordering, resizing and fitting, the column menu, and the Link target column.

use gpui::{Modifiers, MouseButton, Pixels, point, px};

use super::*;
use crate::folder_views::FolderViewStore;
use crate::prefs::Col;
use crate::settings::SettingsStore;

fn change_settings(cx: &mut VisualTestContext, f: impl FnOnce(&mut crate::settings::Settings)) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
        // The workspace applies list prefs on settings changes; these tests have no workspace.
        crate::prefs::apply(&SettingsStore::global(cx).read(cx).settings.clone(), cx);
    });
    cx.run_until_parked();
}

fn apply_prefs(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        crate::prefs::apply(&SettingsStore::global(cx).read(cx).settings.clone(), cx);
    });
    cx.run_until_parked();
}

/// Middle of a column's header. Columns run left to right from Name, each its own width.
fn header_x(view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col) -> (Pixels, Pixels) {
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    let bounds = view.update(cx, |v, _| v.list_bounds_for_test());
    let y = bounds.top() - crate::theme::h_header() / 2.;
    columns.iter().find(|(c, _, _)| *c == col).map_or_else(
        || panic!("{col:?} not in the header: {columns:?}"),
        |&(_, left, width)| (left + width / 2., y),
    )
}

/// Where `col`'s divider is: half a gap past its right edge.
fn divider_x(view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col) -> (Pixels, Pixels) {
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    let bounds = view.update(cx, |v, _| v.list_bounds_for_test());
    let y = bounds.top() - crate::theme::h_header() / 2.;
    columns.iter().find(|(c, _, _)| *c == col).map_or_else(
        || panic!("{col:?} not in the header: {columns:?}"),
        |&(_, left, width)| (left + width + crate::theme::s_12() / 2., y),
    )
}

fn click_header(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    col: Col,
    modifiers: Modifiers,
) {
    let (x, y) = header_x(view, cx, col);
    cx.simulate_click(point(x, y), modifiers);
    cx.run_until_parked();
}

/// Where `col` is among the sort keys (0 is the primary) and its direction, as its header shows
/// them with its arrow and number.
fn key(view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col) -> Option<(usize, bool)> {
    let column = col.sort_column()?;
    view.update(cx, |v, _| v.sort.key_of(column))
}

/// The Details header as a screen reader reads it: its column headers' names, left to right.
pub(super) fn header_read(cx: &mut VisualTestContext) -> Vec<String> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| n.role() == "ColumnHeader")
        .map(|n| n.label().to_owned())
        .collect()
}

/// The names `cols`' headers have.
pub(super) fn header_names(cols: &[Col]) -> Vec<String> {
    cols.iter().map(|c| c.label().into_owned()).collect()
}

/// Plain click sorts by one column; Shift+click adds the next key (and flips it when clicked
/// again); a plain click goes back to one key. The keys are remembered for the folder.
#[gpui::test]
fn shift_click_adds_sort_keys(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\m",
        vec![
            file("a.txt", 5),
            file("b.txt", 9),
            file("c.jpg", 5),
            file("d.jpg", 9),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    apply_prefs(cx);

    click_header(&view, cx, Col::Type, Modifiers::none());
    wait_until(cx, &view, "by type", |v| {
        names(v) == ["c.jpg", "d.jpg", "a.txt", "b.txt"]
    });
    click_header(&view, cx, Col::Size, Modifiers::shift());
    wait_until(cx, &view, "type, then largest first", |v| {
        names(v) == ["d.jpg", "c.jpg", "b.txt", "a.txt"]
    });
    assert_eq!(key(&view, cx, Col::Type), Some((0, true)));
    assert_eq!(key(&view, cx, Col::Size), Some((1, false)));
    let remembered = cx.update(|_, cx| {
        FolderViewStore::global(cx)
            .read(cx)
            .peek(Path::new(r"C:\m"))
    });
    assert_eq!(
        remembered.and_then(|v| v.then[0]).map(|k| k.column),
        Some(SortColumn::Size),
        "the second key is remembered for the folder"
    );

    click_header(&view, cx, Col::Size, Modifiers::shift());
    wait_until(cx, &view, "type, then smallest first", |v| {
        names(v) == ["c.jpg", "d.jpg", "a.txt", "b.txt"]
    });
    click_header(&view, cx, Col::Size, Modifiers::none());
    wait_until(cx, &view, "size alone", |v| {
        names(v) == ["d.jpg", "b.txt", "c.jpg", "a.txt"]
    });
    assert_eq!(key(&view, cx, Col::Type), None);
    assert_eq!(view.update(cx, |v, _| v.sort.key_count()), 1);
}

/// Without folder views remembered, the columns are app-wide: what the tests below change is
/// saved in settings (with them, the folder's own, see `tests/folder_views.rs`).
fn app_wide_columns(cx: &mut VisualTestContext) {
    change_settings(cx, |st| st.remember_folder_views = false);
}

/// Dragging a header onto another moves it there, saved in settings.
#[gpui::test]
fn dragging_a_header_reorders_columns(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\r", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    app_wide_columns(cx);
    apply_prefs(cx);
    assert_eq!(
        header_read(cx),
        header_names(&[Col::Name, Col::Modified, Col::Type, Col::Size])
    );
    let from = header_x(&view, cx, Col::Size);
    let to = header_x(&view, cx, Col::Modified);
    cx.simulate_mouse_down(point(from.0, from.1), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(from.0 - px(20.), from.1),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(point(to.0, to.1), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(to.0, to.1), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    apply_prefs(cx);
    assert_eq!(
        header_read(cx),
        header_names(&[Col::Name, Col::Size, Col::Modified, Col::Type])
    );
    let order = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .column_order
            .clone()
    });
    assert_eq!(order.first().map(String::as_str), Some("size"), "{order:?}");
    assert_eq!(
        view.update(cx, |v, _| v.sort.column),
        SortColumn::Name,
        "a drag is not a click"
    );
}

/// The header's right-click menu lists every optional column, checked when shown, and switches
/// the same settings as the Settings page.
#[gpui::test]
fn header_menu_toggles_columns(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\h",
        vec![Entry::new("a.TXT", EntryKind::File, 1, None, 0x21)],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\h");
    wait_until(cx, &view, "load", loaded(r"C:\h"));
    app_wide_columns(cx);
    apply_prefs(cx);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_header_menu(point(px(300.), px(60.)), window, cx);
        });
    });
    let checked = view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map(crate::explorer::ContextMenuForTest::checked_labels)
    });
    assert_eq!(
        checked,
        Some(vec![
            t!("col.modified").into_owned(),
            t!("col.type").into_owned(),
            t!("col.size").into_owned(),
        ])
    );
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("col.link_target").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::ToggleColumn(Col::Attributes));
    apply_prefs(cx);
    assert!(cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.show_attributes));
    change_settings(cx, |st| st.show_extension = true);
    assert_eq!(
        header_read(cx),
        header_names(&[
            Col::Name,
            Col::Modified,
            Col::Type,
            Col::Extension,
            Col::Attributes,
            Col::Size
        ])
    );
    // Attributes sort by their letters.
    click_header(&view, cx, Col::Attributes, Modifiers::none());
    assert_eq!(
        view.update(cx, |v, _| v.sort.column),
        SortColumn::Attributes
    );
}

/// Drags `col`'s divider (on its right edge) by `dx`.
fn drag_divider(view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col, dx: Pixels) {
    let (x, y) = divider_x(view, cx, col);
    cx.simulate_mouse_down(point(x, y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(x + dx / 2., y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(x + dx, y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(x + dx, y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn columns(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<(Col, Pixels, Pixels)> {
    view.update(cx, |v, _| v.header_columns_for_test())
}

fn saved_width(cx: &mut VisualTestContext, col: Col) -> Option<u16> {
    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .column_widths
            .get(col)
    })
}

/// Each column's divider is on its right edge, like Explorer's: dragging Size's makes Size wider
/// and leaves the columns before it alone; dragging Name's sizes Name and moves every other
/// column along. Both are saved, Name's too.
#[gpui::test]
fn a_right_edge_divider_sizes_its_own_column(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1), file("b.txt", 2)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(px(1600.), px(800.)));
    app_wide_columns(cx);
    apply_prefs(cx);
    let before = columns(&view, cx);
    let size = |cols: &[(Col, Pixels, Pixels)]| cols.iter().find(|c| c.0 == Col::Size).copied();
    let (_, size_left, size_w) = size(&before).unwrap();

    drag_divider(&view, cx, Col::Size, px(40.));
    let after = columns(&view, cx);
    assert_eq!(size(&after), Some((Col::Size, size_left, size_w + px(40.))));
    assert_eq!(
        before[..3],
        after[..3],
        "Name, Modified and Type keep their place and width"
    );
    assert_eq!(saved_width(cx, Col::Size), Some(84 + 40));
    let row = view.update(cx, |v, _| v.row_width_for_test()).unwrap();

    let name_w = after[0].2;
    drag_divider(&view, cx, Col::Name, px(-30.));
    let moved = columns(&view, cx);
    assert_eq!(moved[0].2, name_w - px(30.));
    let close = |a: Pixels, b: Pixels| (a - b).abs() < px(0.01);
    for (was, now) in after.iter().zip(&moved).skip(1) {
        assert!(
            close(now.1, was.1 - px(30.)),
            "{:?} moves with Name's edge",
            now.0
        );
        assert_eq!(now.2, was.2, "{:?} keeps its width", now.0);
    }
    let shorter = view.update(cx, |v, _| v.row_width_for_test()).unwrap();
    assert!(close(shorter, row - px(30.)), "rows end with the columns");
    let name_saved = f32::from(name_w - px(30.)).round() as u16;
    assert_eq!(saved_width(cx, Col::Name), Some(name_saved));
    assert_eq!(
        view.update(cx, |v, _| v.sort.column),
        SortColumn::Name,
        "resizing doesn't sort"
    );
}

/// Double-clicking a divider fits the column to what the rows on screen show in it.
#[gpui::test]
fn double_clicking_a_divider_fits_the_column(cx: &mut TestAppContext) {
    let long = "a-rather-long-file-name-to-fit-the-column-to.txt";
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\f", vec![file(long, 1), file("b.txt", 2)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\f");
    wait_until(cx, &view, "load", loaded(r"C:\f"));
    cx.simulate_resize(gpui::size(px(1600.), px(800.)));
    app_wide_columns(cx);
    apply_prefs(cx);
    let double_click = |view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col| {
        let (x, y) = divider_x(view, cx, col);
        cx.simulate_click(point(x, y), Modifiers::none());
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: point(x, y),
            modifiers: Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: MouseButton::Left,
            position: point(x, y),
            modifiers: Modifiers::none(),
            click_count: 2,
        });
        cx.run_until_parked();
    };
    double_click(&view, cx, Col::Name);
    // The test text system draws every character 0.6 em wide: the icon and its gap, the long
    // name at 14 px and a little air.
    let chars = f32::from(u16::try_from(long.len()).unwrap());
    let want =
        (crate::theme::icon() + crate::theme::s_12() + px(chars * 14. * 0.6) + px(4.)).ceil();
    let name = columns(&view, cx)[0].2;
    assert_eq!(name, want);
    let saved = f32::from(want) as u16;
    assert_eq!(saved_width(cx, Col::Name), Some(saved));
    // Type fits its widest label ("TXT File" or the like), narrower than its default.
    double_click(&view, cx, Col::Type);
    let fitted = crate::prefs::width(Col::Type);
    assert!(fitted < crate::theme::col_type(), "{fitted:?}");
    assert_eq!(
        saved_width(cx, Col::Type).map(|w| px(f32::from(w))),
        Some(fitted)
    );
}

/// Ctrl+numpad plus (the `FitColumns` action, also the header menu's "Size all columns to fit")
/// fits every shown column at once, like a double-click on each divider, and saves the widths; in
/// the grid view it does nothing.
#[gpui::test]
fn fitting_all_columns_at_once(cx: &mut TestAppContext) {
    let long = "a-rather-long-file-name-to-fit-the-column-to.txt";
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\f", vec![file(long, 1), file("b.txt", 2)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\f");
    wait_until(cx, &view, "load", loaded(r"C:\f"));
    cx.simulate_resize(gpui::size(px(1600.), px(800.)));
    app_wide_columns(cx);
    apply_prefs(cx);
    cx.dispatch_action(crate::explorer::FitColumns);
    cx.run_until_parked();
    let chars = f32::from(u16::try_from(long.len()).unwrap());
    let want =
        (crate::theme::icon() + crate::theme::s_12() + px(chars * 14. * 0.6) + px(4.)).ceil();
    let all = columns(&view, cx);
    assert_eq!(all[0].2, want, "Name fits its longest name");
    assert_eq!(saved_width(cx, Col::Name), Some(f32::from(want) as u16));
    for col in [Col::Modified, Col::Type, Col::Size] {
        let fitted = crate::prefs::width(col);
        assert_eq!(
            saved_width(cx, col).map(|w| px(f32::from(w))),
            Some(fitted),
            "{col:?} is saved as fitted"
        );
    }
    assert!(
        crate::prefs::width(Col::Type) < crate::theme::col_type(),
        "Type is narrower than its default"
    );
    // The same from the header's menu, after sizing a column by hand.
    drag_divider(&view, cx, Col::Type, px(80.));
    assert!(crate::prefs::width(Col::Type) > crate::theme::col_type());
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_header_menu(point(px(300.), px(60.)), window, cx);
        });
    });
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("menu.fit_columns").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::FitColumns);
    assert!(crate::prefs::width(Col::Type) < crate::theme::col_type());
    // No Details header, nothing to fit.
    drag_divider(&view, cx, Col::Type, px(80.));
    let wide = crate::prefs::width(Col::Type);
    cx.dispatch_action(crate::explorer::ViewIcons);
    cx.run_until_parked();
    cx.dispatch_action(crate::explorer::FitColumns);
    cx.run_until_parked();
    assert_eq!(crate::prefs::width(Col::Type), wide);
}

/// #2752: a size is written as large as the type and the date beside it, and fitting the column
/// measures it at that size.
#[gpui::test]
fn sizes_are_as_large_as_the_other_details(cx: &mut TestAppContext) {
    const BYTES: u64 = 10_000_000_000;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\f", vec![file("big.bin", BYTES)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\f");
    wait_until(cx, &view, "load", loaded(r"C:\f"));
    cx.simulate_resize(gpui::size(px(1600.), px(800.)));
    app_wide_columns(cx);
    apply_prefs(cx);
    // In whole KB, so long that its width isn't the column's narrowest.
    arke_core::format::set_kb_column(true);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let text = arke_core::format::format_size_column(BYTES);
    let size = drawn(cx, format!("size:big.bin:{text}").leak());
    // Neither cell is given a height: each is its line of text.
    assert_eq!(size.size.height, drawn(cx, "cell-type").size.height);

    cx.dispatch_action(crate::explorer::FitColumns);
    cx.run_until_parked();
    // The test text system draws every character 0.6 em wide.
    let chars = f32::from(u16::try_from(text.chars().count()).unwrap());
    let want = px(chars * 12. * 0.6) + px(4.);
    let fitted = crate::prefs::width(Col::Size);
    assert!(
        fitted >= want && fitted <= want + px(1.),
        "{fitted:?} for {want:?} of {text}"
    );
}

/// #1398: the header's menu starts, as File Explorer's, with "Size column to fit" for the column
/// right-clicked and "Size all columns to fit", then a separator. The first sizes only that
/// column; past the last column there is none, and it is greyed.
#[gpui::test]
fn the_header_menu_sizes_the_column_clicked(cx: &mut TestAppContext) {
    use crate::explorer::MenuEntryForTest as MenuEntry;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\f", vec![file("a.txt", 1), file("b.txt", 2)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\f");
    wait_until(cx, &view, "load", loaded(r"C:\f"));
    cx.simulate_resize(gpui::size(px(1600.), px(800.)));
    app_wide_columns(cx);
    apply_prefs(cx);
    cx.run_until_parked();
    // The first three rows, as (label, enabled) and a separator as "-".
    let top = |view: &Entity<Explorer>, cx: &mut VisualTestContext, x: Pixels| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_header_menu(point(x, px(60.)), window, cx);
            });
        });
        cx.run_until_parked();
        view.update(cx, |v, _| {
            let menu = v
                .context_menu
                .open
                .as_ref()
                .expect("the header's menu is open");
            let rows: Vec<(String, bool, Option<MenuCommand>)> = menu
                .entries
                .iter()
                .take(3)
                .map(|e| match e {
                    MenuEntry::Item(i) => (i.label.to_string(), i.enabled, Some(i.command)),
                    _ => ("-".to_owned(), false, None),
                })
                .collect();
            rows
        })
    };
    let cells = columns(&view, cx);
    let (_, type_left, type_width) = *cells
        .iter()
        .find(|(col, ..)| *col == Col::Type)
        .expect("Type is shown");
    let rows = top(&view, cx, type_left + type_width / 2.);
    assert_eq!(
        rows,
        [
            (
                t!("menu.fit_column").into_owned(),
                true,
                Some(MenuCommand::FitColumn(Col::Type))
            ),
            (
                t!("menu.fit_columns").into_owned(),
                true,
                Some(MenuCommand::FitColumns)
            ),
            ("-".to_owned(), false, None),
        ]
    );
    // Only the column clicked changes.
    drag_divider(&view, cx, Col::Type, px(80.));
    drag_divider(&view, cx, Col::Modified, px(60.));
    let modified = crate::prefs::width(Col::Modified);
    run_command(&view, cx, MenuCommand::FitColumn(Col::Type));
    assert!(crate::prefs::width(Col::Type) < crate::theme::col_type());
    assert_eq!(crate::prefs::width(Col::Modified), modified);
    // Past the last column: nothing to size.
    let (_, last_left, last_width) = *cells.last().expect("columns");
    let rows = top(&view, cx, last_left + last_width + px(200.));
    assert_eq!(rows[0].0, t!("menu.fit_column").into_owned());
    assert!(!rows[0].1, "greyed past the last column");
    assert!(rows[1].1, "all columns can still be sized");
}

/// Painted bounds of `selector`, which must be drawn.
fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

/// Drags the preview pane's edge (its left border) by `dx`.
fn drag_preview_edge(cx: &mut VisualTestContext, dx: Pixels) {
    let pane = drawn(cx, "preview-pane");
    let at = point(pane.left() + px(3.), pane.center().y);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        at + point(dx / 2., px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(at + point(dx, px(0.)), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at + point(dx, px(0.)), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// #2210: columns that fit leave nothing to scroll sideways at any interface scale or density,
/// so the bar along the bottom stays away.
#[gpui::test]
fn columns_that_fit_dont_scroll_at_any_scale(cx: &mut TestAppContext) {
    use crate::settings::Density;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1), file("b.txt", 2)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    for density in [Density::Compact, Density::Standard] {
        for scale in [80, 90, 100, 110, 125, 150] {
            change_settings(cx, |st| {
                st.density = density;
                st.ui_scale = scale;
            });
            for width in [1728., 1601., 1600.] {
                cx.simulate_resize(gpui::size(px(width), px(900.)));
                cx.run_until_parked();
                let max = view.update(cx, |v, _| v.list_scroll_max_for_test().x);
                assert!(
                    max < px(0.5),
                    "{density:?} at {scale}%, {width} px: {max:?}"
                );
            }
        }
    }
    change_settings(cx, |st| st.ui_scale = 100);
}

/// A reported layout: a 1600 px window with the sidebar, the preview pane dragged to 336 px,
/// Date created on and some columns sized by hand. The columns fit beside the preview pane
/// (Name gives way, the hand-sized columns keep their widths), also after widening the pane or a
/// column by dragging; once Name is at its minimum the list scrolls, and its end clears the
/// preview pane.
#[gpui::test]
fn columns_fit_beside_the_preview_pane(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1), file("b.txt", 2)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    change_settings(cx, |st| {
        st.remember_folder_views = false;
        st.preview_pane = true;
        st.preview_width = Some(336);
        st.show_created = true;
        st.column_widths.set(Col::Created, Some(149));
        st.column_widths.set(Col::Type, Some(149));
        st.column_widths.set(Col::Size, Some(75));
    });
    assert_eq!(view.update(cx, |v, _| v.fit_for_test()), (true, 336.));
    let hand_sized = |cx: &mut VisualTestContext| {
        [Col::Modified, Col::Created, Col::Type, Col::Size].map(|col| {
            let cols = columns(&view, cx);
            cols.iter().find(|c| c.0 == col).map(|c| c.2)
        })
    };
    let widths = [140., 149., 149., 75.].map(|w| Some(px(w)));
    let size_clears_the_preview = |cx: &mut VisualTestContext, when: &str| {
        let size = drawn(cx, "details-header-size");
        let pane = drawn(cx, "preview-pane");
        assert!(
            size.right() <= pane.left(),
            "{when}: the Size header ends at {:?}, under the preview pane from {:?}",
            size.right(),
            pane.left()
        );
    };
    let scroll_max =
        |cx: &mut VisualTestContext| view.update(cx, |v, _| v.list_scroll_max_for_test().x);

    size_clears_the_preview(cx, "336 px preview");
    assert!(scroll_max(cx) < px(0.5), "fits without scrolling");
    assert_eq!(hand_sized(cx), widths);

    // A wider preview pane: Name narrows to make room, the others keep their widths.
    let name = columns(&view, cx)[0].2;
    drag_preview_edge(cx, px(-100.));
    assert_eq!(view.update(cx, |v, _| v.fit_for_test()), (true, 436.));
    assert_eq!(columns(&view, cx)[0].2, name - px(100.));
    size_clears_the_preview(cx, "436 px preview");
    assert!(scroll_max(cx) < px(0.5), "still fits without scrolling");
    assert_eq!(hand_sized(cx), widths);

    // Sizing Size by hand: its divider follows the cursor (Name holds still during the drag),
    // and Name gives up the room on release, down to its minimum.
    drag_divider(&view, cx, Col::Size, px(40.));
    let widths = [140., 149., 149., 115.].map(|w| Some(px(w)));
    assert_eq!(hand_sized(cx), widths);
    assert_eq!(saved_width(cx, Col::Size), Some(115));
    assert_eq!(columns(&view, cx)[0].2, crate::theme::col_name());

    // Wider still: a width dragged to is kept and the columns scroll under it (#1684), Name at
    // its minimum and the others as sized.
    drag_preview_edge(cx, px(-150.));
    assert_eq!(columns(&view, cx)[0].2, crate::theme::col_name());
    assert_eq!(hand_sized(cx), widths);
    assert!(
        scroll_max(cx) > px(0.5),
        "the columns scroll beside the wider preview"
    );
    // A narrower window: the width dragged to is kept as a share of the room it was dragged in,
    // so the preview shrinks with the window, the list never below its bare minimum (#1684).
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    cx.run_until_parked();
    let (shown, fit) = view.update(cx, |v, _| v.fit_for_test());
    assert!(shown);
    assert!(fit > 0. && fit < 586., "shrunk with the window: {fit}");
    let (list, bare) = view.update(cx, |v, _| {
        (v.list_bounds_for_test().size.width, v.bare_list_width())
    });
    assert!(list >= bare - px(1.), "{list:?} keeps {bare:?}");
    // A window too narrow for the preview and the bare list: the preview is not drawn, and still
    // switched on.
    cx.simulate_resize(gpui::size(px(500.), px(900.)));
    cx.run_until_parked();
    assert!(!view.update(cx, |v, _| v.fit_for_test()).0, "hidden");
    assert!(
        cx.update(|_, cx| crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .preview_pane),
        "still on"
    );
    // Back in the window it was dragged in: exactly the width dragged.
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.fit_for_test()), (true, 586.));
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    cx.simulate_event(gpui::ScrollEvent {
        position: list.origin + point(px(80.), px(40.)),
        delta: gpui::ScrollDelta::Pixels(point(px(-2000.), px(0.))),
        ..gpui::ScrollEvent::default()
    });
    cx.run_until_parked();
    size_clears_the_preview(cx, "scrolled to the end");
}

/// Links get their target in the Link target column (read in the background) and "Go to link
/// target", which opens the target's folder with the target selected.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn link_target_column_and_go_to_target(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\l",
        vec![
            Entry::new("proj", EntryKind::Link { is_dir: true }, 0, None, 0x410),
            Entry::new(
                "note.txt",
                EntryKind::Link { is_dir: false },
                0,
                None,
                0x400,
            ),
            file("plain.txt", 1),
        ],
    );
    fs.insert_link(r"C:\l\proj", r"D:\code\proj");
    fs.insert_dir(r"D:\code", vec![dir("proj"), file("other.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\l");
    wait_until(cx, &view, "load", loaded(r"C:\l"));
    change_settings(cx, |st| st.show_link_target = true);
    // The column's text is read with its row, as a screen reader reads the other columns.
    let row_read = |cx: &mut VisualTestContext, name: &str| -> Option<String> {
        screen::connect(cx);
        let start = format!("{name}, ");
        screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .map(|n| n.label().to_owned())
            .find(|label| label == name || label.starts_with(&start))
    };
    wait_screen(cx, "link target read", |cx| {
        row_read(cx, "proj").is_some_and(|row| row.ends_with(r", D:\code\proj"))
    });
    let note = row_read(cx, "note.txt").expect("note.txt's row is listed");
    assert!(
        !note.contains(r":\"),
        "unreadable links show nothing: {note}"
    );

    let row = |v: &Explorer, name: &str| names(v).iter().position(|n| n == name);
    let plain = view.update(cx, |v, _| row(v, "plain.txt"));
    right_click(&view, cx, plain);
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        !labels.contains(&t!("menu.go_to_link_target").into_owned()),
        "{labels:?}"
    );
    let proj = view.update(cx, |v, _| row(v, "proj"));
    right_click(&view, cx, proj);
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("menu.go_to_link_target").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::GoToLinkTarget);
    wait_until(cx, &view, "target folder with the target selected", |v| {
        loaded(r"D:\code")(v) && selected_names(v) == ["proj"]
    });
}

/// #1687: a screen reader reads of an item what its view shows: the name alone in the views
/// without columns, the name and the columns shown, in their order, in Details, and a search
/// result's own columns in the results.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_is_read_as_its_view_shows_it(cx: &mut TestAppContext) {
    use crate::explorer::ViewMode;
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let note = Entry::new("notes.txt", EntryKind::File, 1536, Some(time), 0x21);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\read", vec![note.clone()]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\read");
    wait_until(cx, &view, "load", loaded(r"C:\read"));
    app_wide_columns(cx);
    let read = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::connect(cx);
        let mut rows = screen::Screen::read(cx).labels("ListBoxOption");
        rows.retain(|row| row.starts_with("notes.txt"));
        rows
    };
    // What the fake shell makes of any time.
    let date = "2026-01-01 00:00";
    let size = arke_core::format::format_size(1536);
    let kind = arke_core::format::type_label(&note);

    let show = |cx: &mut VisualTestContext, action: &dyn gpui::Action| {
        cx.update(|window, cx| window.dispatch_action(action.boxed_clone(), cx));
        cx.run_until_parked();
    };
    let views: [(&dyn gpui::Action, ViewMode); 4] = [
        (&crate::explorer::ViewIconsMedium, ViewMode::Icons),
        (&crate::explorer::ViewList, ViewMode::List),
        (&crate::explorer::ViewColumns, ViewMode::Columns),
        (&crate::explorer::ViewPhotos, ViewMode::Photos),
    ];
    for (action, mode) in views {
        show(cx, action);
        assert_eq!(view.update(cx, |v, _| v.view_mode), mode);
        assert_eq!(read(cx), ["notes.txt"], "{mode:?}");
    }

    show(cx, &crate::explorer::ViewDetails);
    assert_eq!(
        read(cx),
        [["notes.txt", date, &kind, &size].join(", ")],
        "Details, its columns in their order"
    );
    change_settings(cx, |st| {
        st.show_type = false;
        st.show_extension = true;
        st.show_attributes = true;
    });
    assert_eq!(
        read(cx),
        [["notes.txt", date, ".txt", "RA", &size].join(", ")],
        "Type hidden, Extension and Attributes shown"
    );
    change_settings(cx, |st| {
        st.show_modified = false;
        st.show_type = true;
        st.show_extension = false;
        st.column_order = ["size", "attributes", "type"].map(str::to_owned).to_vec();
    });
    assert_eq!(
        read(cx),
        [["notes.txt", &size, "RA", &kind].join(", ")],
        "another order, without a date"
    );

    // Search results have columns of their own: Location, Date modified, Size.
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("notes");
    wait_until(cx, &view, "the hit", |v| final_hits(v) == ["notes.txt"]);
    let here = t!("list.here");
    assert_eq!(
        read(cx),
        [["notes.txt", &here, date, &size].join(", ")],
        "a search result"
    );
}

/// #2413: a screen reader reads a date in the form the date setting shows it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_date_is_read_as_the_date_setting_shows_it(cx: &mut TestAppContext) {
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let note = Entry::new("notes.txt", EntryKind::File, 1536, Some(time), 0x20);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\read", vec![note]);
    let shell = Arc::new(FakeShell::default());
    *shell.short_date.lock() = Some("Today 07:49".to_owned());
    let (view, cx) = setup(cx, fs, shell, r"C:\read");
    wait_until(cx, &view, "load", loaded(r"C:\read"));
    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    let read = |cx: &mut VisualTestContext| -> String {
        screen::connect(cx);
        screen::Screen::read(cx)
            .labels("ListBoxOption")
            .into_iter()
            .find(|row| row.starts_with("notes.txt"))
            .expect("the row is listed")
    };
    let short = read(cx);
    assert!(short.contains(", Today 07:49, "), "{short}");
    change_settings(cx, |st| st.full_dates = true);
    let full = read(cx);
    assert!(full.contains(", 2026-01-01 00:00, "), "{full}");
}

/// A folder of pictures at `dir`: each of `shapes` is a PNG of that width and height, named in
/// order `a.png`, `b.png`..., plus a text file. Unique paths per test: the header cache is shared.
fn dimensions_fs(dir: &str, shapes: &[(u32, u32)]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let mut entries = vec![file("note.txt", 5)];
    for (i, &(w, h)) in shapes.iter().enumerate() {
        let name = format!(
            "{}.png",
            char::from(b'a' + u8::try_from(i).expect("few shapes"))
        );
        let bytes = png_bytes(w, h);
        entries.push(file(&name, bytes.len() as u64));
        fs.set_content(format!(r"{dir}\{name}"), bytes);
    }
    fs.insert_dir(dir, entries);
    fs
}

/// #151: the Dimensions column is off by default, and a folder shown without it reads no picture
/// header. Turned on, a picture's row shows its width and height once its header is read in the
/// background (the screen reader reads them with the row), and a text file shows nothing. Turned
/// off again, the column goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dimensions_column_shows_picture_sizes_once_read(cx: &mut TestAppContext) {
    let dir = r"C:\dim151a";
    let (view, cx) = setup(
        cx,
        dimensions_fs(dir, &[(400, 300), (50, 20)]),
        Arc::new(FakeShell::default()),
        dir,
    );
    wait_until(cx, &view, "load", loaded(dir));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    assert_eq!(
        view.update(cx, |v, _| v.dimension_reads_for_test()),
        0,
        "no header is read while the column is off"
    );
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().all(|(c, ..)| *c != Col::Dimensions));

    change_settings(cx, |st| st.show_dimensions = true);
    let row_read = |cx: &mut VisualTestContext, name: &str| -> Option<String> {
        screen::connect(cx);
        let start = format!("{name}, ");
        screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .map(|n| n.label().to_owned())
            .find(|label| label == name || label.starts_with(&start))
    };
    wait_screen(cx, "sizes read", |cx| {
        // Size comes after it.
        row_read(cx, "a.png").is_some_and(|row| row.contains(", 400 \u{d7} 300, "))
            && row_read(cx, "b.png").is_some_and(|row| row.contains(", 50 \u{d7} 20, "))
    });
    let note = row_read(cx, "note.txt").expect("note.txt's row is listed");
    assert!(!note.contains('\u{d7}'), "a text file has no size: {note}");
    assert_eq!(
        view.update(cx, |v, _| v.dimension_reads_for_test()),
        2,
        "only the two pictures were asked for"
    );

    change_settings(cx, |st| st.show_dimensions = false);
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().all(|(c, ..)| *c != Col::Dimensions));
}

/// A JPEG XL file's size is read from its header like a PNG's, though Arke can't decode it
/// (#1661).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dimensions_column_shows_a_jpeg_xl_size(cx: &mut TestAppContext) {
    let dir = r"C:\dim1661";
    let fs = FakeFs::new();
    // A bare codestream: a height of 30 eights (240), the ratio 4:3 for the width.
    let bytes = vec![0xFF, 0x0A, 0xFB, 0x02];
    fs.set_content(format!(r"{dir}\photo.jxl"), bytes.clone());
    fs.insert_dir(dir, vec![file("photo.jxl", bytes.len() as u64)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    change_settings(cx, |st| st.show_dimensions = true);
    wait_screen(cx, "size read", |cx| {
        screen::connect(cx);
        screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .any(|n| n.label().contains(", 320 \u{d7} 240, "))
    });
}

/// #151: a click on the Dimensions header sorts by pixel count, largest first (not by width or
/// by file size), once every picture's header is read.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dimensions_column_sorts_by_pixel_count(cx: &mut TestAppContext) {
    let dir = r"C:\dim151b";
    // 90 000, 40 000 and 100 000 pixels: by width b comes first, by pixels c does.
    let (view, cx) = setup(
        cx,
        dimensions_fs(dir, &[(300, 300), (400, 100), (100, 1000)]),
        Arc::new(FakeShell::default()),
        dir,
    );
    wait_until(cx, &view, "load", loaded(dir));
    change_settings(cx, |st| st.show_dimensions = true);
    click_header(&view, cx, Col::Dimensions, Modifiers::none());
    wait_until(cx, &view, "sorted by pixels", |v| {
        names(v) == ["c.png", "a.png", "b.png", "note.txt"]
    });
    click_header(&view, cx, Col::Dimensions, Modifiers::none());
    wait_until(cx, &view, "sorted the other way", |v| {
        names(v) == ["note.txt", "b.png", "a.png", "c.png"]
    });
}

/// A folder at `dir` with a video of each kind the column reads (mp4, mkv), two songs (mp3, flac),
/// a video the system can't read (`silent*` has no details) and a text file. The shell tells each
/// one's length by name; a.mp4 has the fake's default 3:07.
fn lengths_fs(dir: &str) -> (Arc<FakeFs>, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![
            file("a.mp4", 10),
            file("b.mkv", 20),
            file("c.mp3", 30),
            file("d.flac", 40),
            file("silent.mp4", 50),
            file("note.txt", 5),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    {
        let mut lengths = shell.media_lengths.lock();
        lengths.insert("b.mkv".to_owned(), 3_765_000);
        lengths.insert("c.mp3".to_owned(), 65_000);
        lengths.insert("d.flac".to_owned(), 5_000);
    }
    (fs, shell)
}

/// #1497: the Length column is off by default, and a folder shown without it asks for no length.
/// Turned on, a video's or song's row shows its length once read in the background ("3:07",
/// "1:02:45"; the screen reader reads it with the row), and a text file or a file the system can't
/// read shows nothing. Turned off again, the column goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn length_column_shows_lengths_once_read(cx: &mut TestAppContext) {
    let dir = r"C:\len1497a";
    let (fs, shell) = lengths_fs(dir);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    assert_eq!(
        view.update(cx, |v, _| v.length_reads_for_test()),
        0,
        "no length is asked for while the column is off"
    );
    assert!(shell.detail_reads.lock().is_empty(), "nothing was read");
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().all(|(c, ..)| *c != Col::Length));

    change_settings(cx, |st| st.show_length = true);
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().any(|(c, ..)| *c == Col::Length));
    let row_read = |cx: &mut VisualTestContext, name: &str| -> Option<String> {
        screen::connect(cx);
        let start = format!("{name}, ");
        screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .map(|n| n.label().to_owned())
            .find(|label| label == name || label.starts_with(&start))
    };
    // The size comes after it.
    let has = |row: Option<String>, length: &str| {
        row.is_some_and(|row| row.contains(&format!(", {length}, ")))
    };
    wait_screen(cx, "lengths read", |cx| {
        has(row_read(cx, "a.mp4"), "3:07")
            && has(row_read(cx, "b.mkv"), "1:02:45")
            && has(row_read(cx, "c.mp3"), "1:05")
            && has(row_read(cx, "d.flac"), "0:05")
    });
    for blank in ["silent.mp4", "note.txt"] {
        let row = row_read(cx, blank).expect("the row is listed");
        assert!(!row.contains(':'), "{blank} has no length: {row}");
    }
    assert_eq!(
        view.update(cx, |v, _| v.length_reads_for_test()),
        5,
        "the four files and the unreadable video were asked for, not the text file"
    );

    change_settings(cx, |st| st.show_length = false);
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().all(|(c, ..)| *c != Col::Length));
}

/// #1497: a click on the Length header sorts the longest first; a second click the shortest first.
/// Files without a length (a text file, a video that can't be read) come after the rest both ways.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn length_column_sorts_by_length_with_blanks_last(cx: &mut TestAppContext) {
    let dir = r"C:\len1497b";
    let (fs, shell) = lengths_fs(dir);
    let (view, cx) = setup(cx, fs, shell, dir);
    wait_until(cx, &view, "load", loaded(dir));
    change_settings(cx, |st| st.show_length = true);
    click_header(&view, cx, Col::Length, Modifiers::none());
    // 1:02:45, 3:07, 1:05, 0:05; the two blanks follow in the sort's direction.
    wait_until(cx, &view, "longest first", |v| {
        names(v)
            == [
                "b.mkv",
                "a.mp4",
                "c.mp3",
                "d.flac",
                "silent.mp4",
                "note.txt",
            ]
    });
    click_header(&view, cx, Col::Length, Modifiers::none());
    wait_until(cx, &view, "shortest first", |v| {
        names(v)
            == [
                "d.flac",
                "c.mp3",
                "a.mp4",
                "b.mkv",
                "note.txt",
                "silent.mp4",
            ]
    });
}

/// #1497: only the rows on screen (and a few below) are asked for their length, not the whole
/// folder, and an online-only cloud file is never asked: reading it would download it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn length_column_reads_only_what_is_on_screen_and_never_a_cloud_file(cx: &mut TestAppContext) {
    let dir = r"C:\len1497c";
    let fs = FakeFs::new();
    // FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: online-only.
    let online_only = Entry::new("cloud.mp4", EntryKind::File, 10, None, 0x0040_0000);
    let mut entries = vec![online_only];
    entries.extend((0..300).map(|i| file(&format!("m{i:03}.mp4"), 10)));
    fs.insert_dir(dir, entries);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    // A folder of videos opens in Icons.
    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    change_settings(cx, |st| st.show_length = true);
    wait_until(cx, &view, "the first rows are read", |v| {
        v.length_reads_for_test() > 0
    });
    cx.run_until_parked();
    let asked = view.update(cx, |v, _| v.length_reads_for_test());
    assert!(asked > 0 && asked < 100, "{asked} of 301 files asked for");
    let read = shell.detail_reads.lock().clone();
    assert!(
        read.iter().all(|p| !p.ends_with("m299.mp4")),
        "a row far below the screen was read"
    );
    assert!(
        read.iter().all(|p| !p.ends_with("cloud.mp4")),
        "an online-only file was read"
    );
}

/// #2171: the Bitrate column is off by default and then nothing is read. Turned on, a video's or
/// song's row shows its bitrate as the preview writes it, and a file without one shows nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn bitrate_column_shows_bitrates_once_read(cx: &mut TestAppContext) {
    let dir = r"C:\rate2171a";
    let (fs, shell) = lengths_fs(dir);
    shell
        .media_bitrates
        .lock()
        .insert("c.mp3".to_owned(), 320_000);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    assert!(shell.detail_reads.lock().is_empty(), "nothing was read");
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().all(|(c, ..)| *c != Col::Bitrate));

    change_settings(cx, |st| st.show_bitrate = true);
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().any(|(c, ..)| *c == Col::Bitrate));
    let row_read = |cx: &mut VisualTestContext, name: &str| -> Option<String> {
        screen::connect(cx);
        let start = format!("{name}, ");
        screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .map(|n| n.label().to_owned())
            .find(|label| label == name || label.starts_with(&start))
    };
    let has = |row: Option<String>, text: &str| {
        row.is_some_and(|row| row.contains(&format!(", {text}, ")))
    };
    wait_screen(cx, "bitrates read", |cx| {
        has(row_read(cx, "a.mp4"), "4,500 kbps") && has(row_read(cx, "c.mp3"), "320 kbps")
    });
    for blank in ["silent.mp4", "note.txt"] {
        let row = row_read(cx, blank).expect("the row is listed");
        assert!(!row.contains("kbps"), "{blank} has no bitrate: {row}");
    }

    change_settings(cx, |st| st.show_bitrate = false);
    let columns = view.update(cx, |v, _| v.header_columns_for_test());
    assert!(columns.iter().all(|(c, ..)| *c != Col::Bitrate));
}

/// #2171: a click on the Bitrate header sorts the highest first; a second click the lowest first.
/// Files without a bitrate come after the rest both ways.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn bitrate_column_sorts_by_bitrate_with_blanks_last(cx: &mut TestAppContext) {
    let dir = r"C:\rate2171b";
    let (fs, shell) = lengths_fs(dir);
    {
        let mut bitrates = shell.media_bitrates.lock();
        bitrates.insert("a.mp4".to_owned(), 4_000_000);
        bitrates.insert("b.mkv".to_owned(), 8_000_000);
        bitrates.insert("c.mp3".to_owned(), 128_000);
        bitrates.insert("d.flac".to_owned(), 900_000);
    }
    let (view, cx) = setup(cx, fs, shell, dir);
    wait_until(cx, &view, "load", loaded(dir));
    change_settings(cx, |st| st.show_bitrate = true);
    click_header(&view, cx, Col::Bitrate, Modifiers::none());
    wait_until(cx, &view, "highest first", |v| {
        names(v)
            == [
                "b.mkv",
                "a.mp4",
                "d.flac",
                "c.mp3",
                "silent.mp4",
                "note.txt",
            ]
    });
    click_header(&view, cx, Col::Bitrate, Modifiers::none());
    wait_until(cx, &view, "lowest first", |v| {
        names(v)
            == [
                "c.mp3",
                "d.flac",
                "a.mp4",
                "b.mkv",
                "note.txt",
                "silent.mp4",
            ]
    });
}

/// #2171: with the Length and Bitrate columns both shown, a file is asked of the system once.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn bitrate_column_shares_the_read_with_length(cx: &mut TestAppContext) {
    let dir = r"C:\rate2171c";
    let (fs, shell) = media_mix_fs(dir, &["a.mp4"]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    change_settings(cx, |st| {
        st.show_length = true;
        st.show_bitrate = true;
    });
    wait_screen(cx, "lengths and bitrates read", |cx| {
        screen::connect(cx);
        let read = screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .filter(|n| n.label().contains(", 3:07, ") && n.label().contains(", 4,500 kbps, "))
            .count();
        read == 2
    });
    let reads = shell.detail_reads.lock().clone();
    for name in ["a.mp4", "song.mp3"] {
        let times = reads.iter().filter(|p| p.ends_with(name)).count();
        assert_eq!(times, 1, "{name} was asked of the system {times} times");
    }
}

/// A folder at `dir` with a video, a song, a picture of 400 × 300 and a text file; the video is
/// 1920 × 1080 unless the shell says otherwise.
fn media_mix_fs(dir: &str, videos: &[&str]) -> (Arc<FakeFs>, Arc<FakeShell>) {
    let fs = FakeFs::new();
    let picture = png_bytes(400, 300);
    let mut entries = vec![
        file("song.mp3", 30),
        file("p.png", picture.len() as u64),
        file("note.txt", 5),
    ];
    entries.extend(videos.iter().map(|name| file(name, 10)));
    fs.set_content(format!(r"{dir}\p.png"), picture);
    fs.insert_dir(dir, entries);
    (fs, Arc::new(FakeShell::default()))
}

/// The Dimensions column shows a video's width and height as a picture's, blank for a song, and
/// with the Length column shown too a file is asked of the system once, not once per column.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dimensions_column_shows_video_sizes_and_shares_the_read_with_length(cx: &mut TestAppContext) {
    let dir = r"C:\dim1497a";
    let (fs, shell) = media_mix_fs(dir, &["a.mp4"]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    change_settings(cx, |st| {
        st.show_dimensions = true;
        st.show_length = true;
    });
    let row_read = |cx: &mut VisualTestContext, name: &str| -> Option<String> {
        screen::connect(cx);
        let start = format!("{name}, ");
        screen::Screen::read(cx)
            .with_role("ListBoxOption")
            .map(|n| n.label().to_owned())
            .find(|label| label == name || label.starts_with(&start))
    };
    let has = |row: Option<String>, text: &str| {
        row.is_some_and(|row| row.contains(&format!(", {text}, ")))
    };
    wait_screen(cx, "sizes and lengths read", |cx| {
        has(row_read(cx, "a.mp4"), "1920 \u{d7} 1080")
            && has(row_read(cx, "a.mp4"), "3:07")
            && has(row_read(cx, "p.png"), "400 \u{d7} 300")
            && has(row_read(cx, "song.mp3"), "3:07")
    });
    let song = row_read(cx, "song.mp3").expect("the song's row is listed");
    assert!(!song.contains('\u{d7}'), "a song has no size: {song}");
    let reads = shell.detail_reads.lock().clone();
    for name in ["a.mp4", "song.mp3"] {
        let times = reads.iter().filter(|p| p.ends_with(name)).count();
        assert_eq!(times, 1, "{name} was asked of the system {times} times");
    }
    assert!(
        reads.iter().all(|p| !p.ends_with("p.png")),
        "a picture is read by its header, not through the media details"
    );
}

/// Sorting by Dimensions puts videos and pictures in one order by their pixels, largest first.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn dimensions_sort_puts_videos_among_pictures(cx: &mut TestAppContext) {
    let dir = r"C:\dim1497b";
    let (fs, shell) = media_mix_fs(dir, &["big.mp4", "tiny.mp4"]);
    {
        let mut sizes = shell.media_sizes.lock();
        sizes.insert("big.mp4".to_owned(), (1920, 1080));
        sizes.insert("tiny.mp4".to_owned(), (100, 100));
    }
    let (view, cx) = setup(cx, fs, shell, dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.dispatch_action(crate::explorer::ViewDetails);
    cx.run_until_parked();
    change_settings(cx, |st| st.show_dimensions = true);
    click_header(&view, cx, Col::Dimensions, Modifiers::none());
    // 2 073 600, 120 000 and 10 000 pixels; the song and the text file have none.
    wait_until(cx, &view, "sorted by pixels", |v| {
        names(v) == ["big.mp4", "p.png", "tiny.mp4", "song.mp3", "note.txt"]
    });
}

/// #454: widening a column past the pane keeps every column reachable. The list gets a sideways
/// scroll range (and its scrollbar), the header and the rows move together, and scrolling to the
/// end brings the last column into view. Narrowing the column again leaves nothing to scroll.
#[gpui::test]
fn widening_a_column_past_the_pane_scrolls_the_columns(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\h", vec![file("a.txt", 1), file("b.txt", 2)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\h");
    cx.simulate_resize(gpui::size(px(900.), px(600.)));
    wait_until(cx, &view, "load", loaded(r"C:\h"));
    app_wide_columns(cx);
    apply_prefs(cx);
    let scroll_max =
        |cx: &mut VisualTestContext| view.update(cx, |v, _| v.list_scroll_max_for_test().x);
    let scroll_x = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.list_scroll_for_test().x);
    let size_right = |cx: &mut VisualTestContext| {
        columns(&view, cx)
            .iter()
            .find(|c| c.0 == Col::Size)
            .map_or_default(|c| c.1 + c.2)
    };

    // Everything fits: no sideways range, header and rows at rest.
    assert!(scroll_max(cx) < px(0.5), "fits without scrolling");
    assert_eq!(
        view.update(cx, |v, _| v.header_offset_for_test()),
        Some(px(0.))
    );
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    assert!(size_right(cx) <= list.right());

    // Name made much wider than the pane: the last column is pushed past the pane's edge, but the
    // list can scroll to it.
    drag_divider(&view, cx, Col::Name, px(700.));
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    let row = view.update(cx, |v, _| v.row_width_for_test());
    assert!(row > Some(list.size.width), "{row:?} in {list:?}");
    assert!(scroll_max(cx) > px(0.), "wider than the pane: it scrolls");
    assert!(
        size_right(cx) > list.right(),
        "the last column starts out of reach"
    );

    // A sideways wheel scrolls rows and header together, up to the end.
    cx.simulate_event(gpui::ScrollEvent {
        position: list.origin + point(px(80.), px(40.)),
        delta: gpui::ScrollDelta::Pixels(point(px(-5000.), px(0.))),
        ..gpui::ScrollEvent::default()
    });
    cx.run_until_parked();
    assert_eq!(scroll_x(cx), -scroll_max(cx), "scrolled to the end");
    assert_eq!(
        view.update(cx, |v, _| v.header_offset_for_test()),
        Some(scroll_x(cx)),
        "the header follows the rows"
    );
    assert!(
        size_right(cx) <= list.right(),
        "the last column is reachable: ends at {:?}, pane ends at {:?}",
        size_right(cx),
        list.right()
    );
    // Header and rows clip at the same left edge (the list's, where the inset is), and a column's
    // header sits right over its cells, scrolled or not.
    assert_eq!(
        drawn(cx, "details-header-box").left(),
        list.left(),
        "the header clips where the rows do"
    );
    let type_header = columns(&view, cx)
        .iter()
        .find(|c| c.0 == Col::Type)
        .map_or_default(|c| c.1);
    assert!(
        (drawn(cx, "cell-type").left() - type_header).abs() < px(1.),
        "Type's cells at {:?}, its header at {type_header:?}",
        drawn(cx, "cell-type").left()
    );
    let first_row = drawn(cx, "row-0");
    assert!(
        (first_row.right() - size_right(cx) - crate::theme::s_16()).abs() < px(1.),
        "rows end where the header does: {:?} vs {:?}",
        first_row.right(),
        size_right(cx)
    );

    // Back to a width that fits: nothing left to scroll, everything back in line.
    view.update(cx, |_, cx| {
        crate::prefs::set_width(Col::Name, None, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(scroll_max(cx) < px(0.5), "fits again");
    assert_eq!(
        scroll_x(cx),
        px(0.),
        "offset after fitting again, range {:?}",
        scroll_max(cx)
    );
    assert_eq!(
        view.update(cx, |v, _| v.header_offset_for_test()),
        Some(px(0.)),
        "header after fitting again, list at {:?}",
        scroll_x(cx)
    );
}
