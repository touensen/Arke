// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Browsing › View and sort and Details view: the view and sort of folders that don't
//! remember their own, the folders' own views, and the details columns.

use std::borrow::Cow;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, SharedString, WeakEntity, Window, div, prelude::*,
};
use rust_i18n::t;

use super::rows::{
    Flag, card, choice, choice_flagged, readable, set, sub_row, switch, text_button, two_controls,
};
use super::{Page, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{GroupPick, IconSize, SORT_COLUMNS, ViewMode, group_picks};
use crate::keynav::KeyStop as _;
use crate::prefs::Col;
use crate::settings::{FolderOrder, Settings, SettingsStore, SortBy};
use crate::theme;

/// What a folder can open in, as the default view offers it. The size icons and pictures open at
/// is a slider beside it (#1287, #1737), as in the view options: the two are stored as the
/// settings `default_view` and `default_icon_size`, which a file always had room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum DefaultView {
    Details,
    /// The List view (#364).
    List,
    Icons,
    Columns,
    /// The photo wall (#289), its pictures at twice the icon size's width.
    Photos,
}

impl DefaultView {
    /// What `s` holds.
    pub(in crate::workspace) const fn of(s: &Settings) -> Self {
        match s.default_view {
            ViewMode::Details => Self::Details,
            ViewMode::List => Self::List,
            ViewMode::Icons => Self::Icons,
            ViewMode::Columns => Self::Columns,
            ViewMode::Photos => Self::Photos,
        }
    }

    /// Stores the pick; the size stays as it was.
    pub(in crate::workspace) const fn store(self, s: &mut Settings) {
        s.default_view = match self {
            Self::Details => ViewMode::Details,
            Self::List => ViewMode::List,
            Self::Icons => ViewMode::Icons,
            Self::Columns => ViewMode::Columns,
            Self::Photos => ViewMode::Photos,
        };
    }

    /// Whether the default size sizes this view: icons, or the photo wall's pictures.
    pub(in crate::workspace) const fn sized(self) -> bool {
        matches!(self, Self::Icons | Self::Photos)
    }
}

/// The views a folder can open in.
pub(super) fn default_view_options() -> [(DefaultView, Cow<'static, str>); 5] {
    [
        (DefaultView::Details, t!("settings.view_details")),
        (DefaultView::List, t!("view.list")),
        (DefaultView::Icons, t!("view.icons")),
        (DefaultView::Columns, t!("settings.view_columns")),
        (DefaultView::Photos, t!("settings.view_photos")),
    ]
}

/// The default size in words: the icons' (their name, or pixels between the named sizes), or
/// the photo wall's pictures', as the view options say them.
pub(in crate::workspace) fn default_size_label(s: &Settings) -> Cow<'static, str> {
    if s.default_view == ViewMode::Photos {
        s.default_icon_size.photo_label()
    } else {
        s.default_icon_size.label()
    }
}

pub(super) fn default_view(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let view = DefaultView::of(p.s);
    let pick = choice(
        "default-view",
        &default_view_options(),
        view,
        |st, v| v.store(st),
        p.ui,
    );
    card(
        Icon::ViewList,
        t!("settings.default_view"),
        None,
        if view.sized() {
            two_controls(default_size(p), theme::s_12(), pick)
        } else {
            pick
        },
    )
}

/// The default size slider's width.
fn default_size_w() -> gpui::Pixels {
    theme::scaled_px(160.)
}

/// The size icons or pictures open at in a folder without one of its own (#1287, #1737): the
/// view options' slider, its value before it so the slider stays put while the words change.
/// Ctrl+wheel and the view options still size the folder shown, not this.
fn default_size(p: &Page<'_>) -> AnyElement {
    let size = p.s.default_icon_size;
    let title = if p.s.default_view == ViewMode::Photos {
        t!("view.photo_size")
    } else {
        t!("view.icon_size")
    };
    let value = default_size_label(p.s);
    let track = crate::slider::slider(
        size.fraction(),
        Rc::clone(&p.panel.slider_drag),
        Rc::new(|fraction: f32, _: &mut Window, cx: &mut App| {
            set_default_size(IconSize::from_fraction(fraction), cx);
        }),
    )
    .w(default_size_w())
    .max_w_full();
    // A tab stop of its own: Left and Right step through the sizes Ctrl+wheel stops at, Home and
    // End to either end, as the view options' slider.
    let slider = div()
        .id("default-icon-size")
        .debug_selector(|| "default-icon-size".to_owned())
        .a11y(gpui::Role::Slider, title.into_owned())
        .when(crate::a11y::active(), |d| d.aria_value(value.to_string()))
        .key_stop()
        .rounded(theme::r_8())
        .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            let to = match event.keystroke.key.as_str() {
                "left" | "down" => IconSize::LADDER.into_iter().rev().find(|s| *s < size),
                "right" | "up" => IconSize::LADDER.into_iter().find(|s| *s > size),
                "home" => Some(IconSize::SMALL),
                "end" => Some(IconSize::LARGEST),
                _ => return,
            };
            cx.stop_propagation();
            if let Some(to) = to {
                set_default_size(to, cx);
            }
        })
        .child(track);
    let value = div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(value.into_owned());
    two_controls(value, theme::s_8(), slider)
}

/// Sets the default size, only when it changes: the slider reports every move.
fn set_default_size(size: IconSize, cx: &mut App) {
    if SettingsStore::global(cx)
        .read(cx)
        .settings
        .default_icon_size
        != size
    {
        set(cx, |st| st.default_icon_size = size);
    }
}

/// The columns a folder can be sorted by.
pub(super) fn sort_by_options() -> [(SortBy, Cow<'static, str>); 5] {
    [
        (SortBy::Name, t!("col.name")),
        (SortBy::Modified, t!("col.modified")),
        (SortBy::Type, t!("col.type")),
        (SortBy::Size, t!("col.size")),
        (SortBy::Created, t!("col.created")),
    ]
}

/// The sort, with its direction and where folders go on lines under it.
pub(super) fn sort_by(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let s = p.s;
    card(
        Icon::Sort,
        t!("settings.sort_by"),
        // With per-folder memory on, the default reaches folders, not tabs
        Some(if s.remember_folder_views {
            t!("settings.sort_by_desc_folders")
        } else {
            t!("settings.sort_by_desc")
        }),
        choice(
            "sort-by",
            &sort_by_options(),
            s.sort_by,
            |st, v| st.sort_by = v,
            p.ui,
        ),
    )
}

/// Up or down (`sort_descending`).
pub(super) fn direction_options() -> [(bool, Cow<'static, str>); 2] {
    [
        (false, t!("settings.ascending")),
        (true, t!("settings.descending")),
    ]
}

pub(super) fn sort_direction(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row(
        t!("settings.sort_direction"),
        choice(
            "sort-direction",
            &direction_options(),
            p.s.sort_descending,
            |st, v| st.sort_descending = v,
            p.ui,
        ),
    )
}

/// The "Folders" dropdown's options (#499): before files (File Explorer), always first, mixed.
pub(super) fn folder_order_options() -> [(FolderOrder, Cow<'static, str>); 3] {
    [
        (FolderOrder::First, t!("settings.folders_first")),
        (
            FolderOrder::AlwaysFirst,
            t!("settings.folders_always_first"),
        ),
        (FolderOrder::Mixed, t!("settings.folders_mixed")),
    ]
}

pub(super) fn folder_order(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row(
        t!("settings.folders"),
        choice(
            "folders",
            &folder_order_options(),
            p.s.folders,
            |st, v| st.folders = v,
            p.ui,
        ),
    )
}

/// "Remember view for each folder": the switch, and next to it a way to forget every folder.
/// The button only shows while something is remembered, so pressing it visibly does something.
pub(super) fn folder_views(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let remembered = crate::folder_views::FolderViewStore::global(cx)
        .read(cx)
        .len();
    let reset = if remembered > 0 {
        text_button(
            "reset-folder-views",
            t!("settings.folder_views_reset"),
            |_: &ClickEvent, _, cx: &mut App| {
                let store = crate::folder_views::FolderViewStore::global(cx);
                store.update(cx, crate::folder_views::FolderViewStore::clear);
            },
        )
    } else {
        div()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(readable(t!("settings.folder_views_none").into_owned()))
            .into_any_element()
    };
    card(
        Icon::Folder,
        t!("settings.folder_views"),
        Some(t!("settings.folder_views_desc")),
        two_controls(
            reset,
            theme::s_12(),
            switch("folder-views", p.s.remember_folder_views, |st| {
                st.remember_folder_views = !st.remember_folder_views;
            }),
        ),
    )
}

pub(super) fn columns(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    div()
        .debug_selector(|| "columns-card".to_owned())
        .child(card(
            Icon::ViewColumns,
            t!("settings.columns"),
            Some(t!("settings.columns_desc")),
            column_toggles(p, cx),
        ))
        .into_any_element()
}

/// Short or full dates, each with the time now written that way.
pub(super) fn dates_options() -> [(bool, Cow<'static, str>); 2] {
    [
        (false, crate::prefs::dates_label(false)),
        (true, crate::prefs::dates_label(true)),
    ]
}

pub(super) fn dates(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Info,
        t!("settings.dates"),
        None,
        choice(
            "dates",
            &dates_options(),
            p.s.full_dates,
            |st, v| st.full_dates = v,
            p.ui,
        ),
    )
}

/// 1024 or 1000 bytes to a kilobyte.
pub(super) fn size_units_options() -> [(bool, Cow<'static, str>); 2] {
    [
        (false, t!("settings.size_units_binary")),
        (true, t!("settings.size_units_decimal")),
    ]
}

pub(super) fn size_units(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Dimensions,
        t!("settings.size_units"),
        None,
        choice(
            "size-units",
            &size_units_options(),
            p.s.decimal_sizes,
            |st, v| st.decimal_sizes = v,
            p.ui,
        ),
    )
}

pub(super) fn kb_sizes(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Dimensions,
        t!("settings.kb_sizes"),
        Some(t!("settings.kb_sizes_desc")),
        switch("kb-sizes", p.s.kb_sizes, |st| st.kb_sizes = !st.kb_sizes),
    )
}

/// The default grouping's choices (#1748, #1749): those of the toolbar's "Group by" list, which
/// both take from [`group_picks`], with every column a folder can be sorted by.
pub(super) fn group_options() -> Vec<(GroupPick, Cow<'static, str>)> {
    group_picks(&SORT_COLUMNS)
        .into_iter()
        .map(|pick| (pick, pick.label()))
        .collect()
}

/// The alternative `s` holds as the default grouping: not grouped, by the sort's column or by
/// another. Stored as `group_rows` (on or off, which an older version reads) and `group_by`.
pub(in crate::workspace) fn group_pick_of(s: &Settings) -> GroupPick {
    if s.group_rows {
        s.group_by
            .map_or(GroupPick::BySort, |by| GroupPick::By(by.column()))
    } else {
        GroupPick::Off
    }
}

/// Stores a pick. Not grouped leaves the column as it was, so it is there again when one is
/// picked again; folders as a group of their own flips its own setting.
pub(in crate::workspace) const fn store_group_pick(s: &mut Settings, pick: GroupPick) {
    match pick {
        GroupPick::Off => s.group_rows = false,
        GroupPick::BySort => {
            s.group_rows = true;
            s.group_by = None;
        }
        GroupPick::By(column) => {
            s.group_rows = true;
            s.group_by = Some(SortBy::from_column(column));
        }
        GroupPick::FoldersOwn => s.group_folders_own = !s.group_folders_own,
    }
}

/// Whether folders as a group of their own changes anything while folders are grouped as `s` says
/// (#1814): by the toolbar's own rule, for a folder in the default sort. Grouped by the sort's
/// column it always may, as a folder can be sorted by name or a date while the default isn't.
fn folders_own_counts(s: &Settings) -> bool {
    let grouping = s.default_grouping();
    grouping.on && (grouping.by.is_none() || grouping.folders_own_counts(&s.default_sort()))
}

pub(super) fn group_rows(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::ViewList,
        t!("settings.group_rows"),
        None,
        choice_flagged(
            "group-rows",
            &group_options(),
            (
                group_pick_of(p.s),
                &[Flag {
                    value: GroupPick::FoldersOwn,
                    on: p.s.group_folders_own,
                    usable: folders_own_counts(p.s),
                }],
            ),
            |pick, cx| set(cx, move |st| store_group_pick(st, pick)),
            p.ui,
        ),
    )
}

pub(super) fn details_tree(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Subfolders,
        t!("settings.details_tree"),
        Some(t!("settings.details_tree_desc")),
        switch("details-tree", p.s.details_tree, |st| {
            st.details_tree = !st.details_tree;
        }),
    )
}

/// The key context of a column's label while it has the keyboard.
const COLUMN_CONTEXT: &str = "ColumnLabel";

/// A column's label moves with Alt or Shift+Alt and the arrows, Home or End (#2229), as the rows
/// of Settings › Context menu's order do; the labels sit side by side, so Left and Right move one
/// too.
pub(super) fn bind_keys(cx: &mut App) {
    use crate::key_reorder::Layout;
    crate::key_reorder::bind_alt_keys(cx, COLUMN_CONTEXT, Layout::Tiles);
    crate::key_reorder::bind_keys(cx, COLUMN_CONTEXT, Layout::Tiles);
}

/// The columns' labels while one is moved (#2229): the one dragged, where it would land, and what
/// screen readers were told of the last move by key.
#[derive(Default)]
pub(super) struct ColumnMoves {
    /// The column whose label is dragged.
    lifted: Option<Col>,
    /// The label the pointer is over, and whether on its far half: the dragged one lands after it.
    target: Option<(Col, bool)>,
    said: Option<String>,
    /// Counts the moves, so the same words told twice in a row are read twice.
    turn: usize,
}

/// A column's label being dragged.
#[derive(Clone, Copy)]
struct DraggedColumn(Col);

/// What follows the pointer: the label, lifted off the card.
struct LiftedColumn {
    label: SharedString,
    on: bool,
    /// Where in the label it was taken.
    grabbed: gpui::Point<gpui::Pixels>,
}

impl Render for LiftedColumn {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use crate::theme::UiFont as _;
        let label = column_colors(column_shape(div()), self.on).child(self.label.clone());
        let lifted = div()
            .rounded(theme::R_FULL)
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .ui_font()
            .child(label);
        crate::reorder::follow_pointer(self.grabbed, theme::s_24(), lifted)
    }
}

/// A column's label: a pill with the column's name.
fn column_shape<E: Styled>(el: E) -> E {
    el.h(theme::s_24())
        .px(theme::s_12())
        .flex()
        .items_center()
        .rounded(theme::R_FULL)
        .border_1()
        .text_size(theme::fs_12())
}

/// Its colors: filled with the accent while the column is shown.
fn column_colors<E: Styled>(el: E, on: bool) -> E {
    if on {
        el.bg(theme::signal_wash())
            .border_color(theme::signal_line())
            .text_color(theme::text())
    } else {
        el.border_color(theme::line_strong())
            .text_color(theme::text_subtle())
    }
}

/// The details columns in the order the details header has them (one setting, `column_order`,
/// which a drag of a header writes too), each a label that shows or hides it when clicked. A label
/// is dragged to another place as the rows of Settings › Context menu's order are (#2229): its
/// place left empty, a copy under the pointer, the insertion mark where it lands; from the
/// keyboard, Alt or Shift+Alt with the arrows, Home or End moves it, its new place told. The
/// header's right-click menu flips the same settings, and the header follows a move at once.
fn column_toggles(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let s = p.s;
    let moves = &p.panel.column_moves;
    let weak = cx.entity().downgrade();
    let dragging = cx.has_active_drag();
    let lifted = moves.lifted.filter(|_| dragging);
    let order = crate::prefs::parse_order(&s.column_order);
    let count = order.len();
    // Where the label lands, beside the one under the pointer; not where it would stay.
    let mark = lifted
        .zip(moves.target)
        .filter(|(col, (over, after))| landing(&order, *col, *over, *after).is_some())
        .map(|(_, target)| target);
    let labels = order.iter().enumerate().map(|(ix, &col)| {
        let on = col.enabled_in(s);
        let label = SharedString::from(col.label().into_owned());
        let away = lifted == Some(col);
        let el = column_shape(
            div()
                .id(("col-chip", col as usize))
                .debug_selector(move || format!("col-chip {}", col.key())),
        )
        .a11y_toggle(label.clone(), on)
        .aria_position_in_set(ix)
        .key_stop()
        .key_context(COLUMN_CONTEXT)
        .relative();
        // Lifted, its place stays, empty, and still says where the label lands over it.
        let el = if away {
            el.border_color(theme::line())
        } else {
            column_colors(el, on).when(!on && !dragging, |d| d.hover(|s| s.bg(theme::wash())))
        };
        let el = crate::reorder::draggable(el, false)
            .child(div().when(away, Styled::invisible).child(label.clone()))
            .when_some(mark.filter(|(over, _)| *over == col), |d, (_, after)| {
                d.child(crate::reorder::insertion_mark(true, !after))
            })
            .on_click(move |_, _, cx| {
                set(cx, |st| {
                    if let Some(on) = col.setting(st) {
                        *on = !*on;
                    }
                });
            });
        let start = weak.clone();
        let over = weak.clone();
        let el = el
            .on_drag(DraggedColumn(col), move |dragged, grabbed, _, cx| {
                lift(&start, dragged.0, cx);
                let label = label.clone();
                cx.new(|_| LiftedColumn { label, on, grabbed })
            })
            .on_drag_move(move |e: &gpui::DragMoveEvent<DraggedColumn>, _, cx| {
                if e.bounds.contains(&e.event.position) {
                    let after = e.event.position.x > e.bounds.center().x;
                    aim(&over, Some((col, after)), cx);
                }
            });
        let by_key = |to: crate::key_reorder::KeyMove| {
            let weak = weak.clone();
            move |cx: &mut App| move_by_key(&weak, col, to, cx)
        };
        let (earlier, later, first, last) = (
            by_key(crate::key_reorder::KeyMove::Earlier),
            by_key(crate::key_reorder::KeyMove::Later),
            by_key(crate::key_reorder::KeyMove::First),
            by_key(crate::key_reorder::KeyMove::Last),
        );
        el.on_action(move |_: &crate::key_reorder::MoveEarlier, _, cx| earlier(cx))
            .on_action(move |_: &crate::key_reorder::MoveLater, _, cx| later(cx))
            .on_action(move |_: &crate::key_reorder::MoveFirst, _, cx| first(cx))
            .on_action(move |_: &crate::key_reorder::MoveLast, _, cx| last(cx))
    });
    let labels: Vec<gpui::Stateful<gpui::Div>> = labels.collect();
    let said = moves.said.clone();
    let (left, dropped) = (weak.clone(), weak);
    div()
        .id("column-chips")
        .debug_selector(|| "column-chips".to_owned())
        .a11y(gpui::Role::Group, t!("settings.columns"))
        // Here and not on the labels: Windows is told the number of the list a label is in.
        .aria_size_of_set(count)
        .a11y_announce_each(moves.turn, move || said)
        .flex()
        .flex_wrap()
        .justify_end()
        .gap(theme::s_6())
        .children(labels)
        // Off the labels it lands nowhere; back over one, that says where.
        .on_drag_move(move |e: &gpui::DragMoveEvent<DraggedColumn>, _, cx| {
            if !e.bounds.contains(&e.event.position) {
                aim(&left, None, cx);
            }
        })
        .on_drop(move |dragged: &DraggedColumn, _, cx| let_go(&dropped, dragged.0, cx))
        .into_any_element()
}

/// The place `col` takes, let go beside the label of `over` (after it, or before it), in `order`;
/// `None` where it already is.
fn landing(order: &[Col], col: Col, over: Col, after: bool) -> Option<usize> {
    let from = order.iter().position(|c| *c == col)?;
    let gap = order.iter().position(|c| *c == over)? + usize::from(after);
    let place = if gap > from { gap - 1 } else { gap };
    (place != from).then_some(place)
}

/// The order the columns are in now.
fn column_order(cx: &mut App) -> [Col; Col::MOVABLE.len()] {
    crate::prefs::parse_order(&SettingsStore::global(cx).read(cx).settings.column_order)
}

/// Saves `order`, which the details header follows at once.
fn save_order(order: [Col; Col::MOVABLE.len()], cx: &mut App) {
    set(cx, move |st| {
        st.column_order = crate::prefs::order_keys(&order);
    });
}

/// A drag of `col`'s label starts: its place is left empty, and it lands nowhere yet.
fn lift(weak: &WeakEntity<SettingsPanel>, col: Col, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        panel.column_moves.lifted = Some(col);
        panel.column_moves.target = None;
        cx.notify();
    });
}

/// Notes the label the dragged one would land beside, and draws the mark there; `None` while it
/// is over none.
fn aim(weak: &WeakEntity<SettingsPanel>, target: Option<(Col, bool)>, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        if panel.column_moves.target != target {
            panel.column_moves.target = target;
            cx.notify();
        }
    });
}

/// `col`'s label was let go over the labels: it goes where the mark was.
fn let_go(weak: &WeakEntity<SettingsPanel>, col: Col, cx: &mut App) {
    let target = weak
        .update(cx, |panel, cx| {
            panel.column_moves.lifted = None;
            cx.notify();
            panel.column_moves.target.take()
        })
        .ok()
        .flatten();
    let Some((over, after)) = target else {
        return;
    };
    let order = column_order(cx);
    if let Some(place) = landing(&order, col, over, after) {
        save_order(crate::prefs::placed(order, col, place), cx);
    }
}

/// Alt or Shift+Alt with an arrow, Home or End on `col`'s label: it moves one place (or to an
/// end), as a drag there does, and keeps the keyboard; screen readers are told its new place.
fn move_by_key(
    weak: &WeakEntity<SettingsPanel>,
    col: Col,
    to: crate::key_reorder::KeyMove,
    cx: &mut App,
) {
    let order = column_order(cx);
    let Some(at) = order.iter().position(|c| *c == col) else {
        return;
    };
    let Some(place) = crate::key_reorder::target(at, order.len(), to) else {
        return;
    };
    save_order(crate::prefs::placed(order, col, place), cx);
    let said = crate::key_reorder::position_text(place, order.len());
    let _ = weak.update(cx, |panel, cx| {
        let moves = &mut panel.column_moves;
        moves.said = Some(said);
        moves.turn = moves.turn.wrapping_add(1);
        cx.notify();
    });
}

#[cfg(test)]
mod folder_order_tests {
    use super::*;

    /// #499: the Folders dropdown has three choices, each with its own words and value.
    #[test]
    fn the_folders_dropdown_has_three_options() {
        let options = folder_order_options();
        let values: Vec<FolderOrder> = options.iter().map(|(v, _)| *v).collect();
        assert_eq!(
            values,
            [
                FolderOrder::First,
                FolderOrder::AlwaysFirst,
                FolderOrder::Mixed
            ]
        );
        let mut labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
        assert!(labels.iter().all(|l| !l.is_empty()));
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), 3, "three different labels");
    }
}

#[cfg(test)]
mod default_view_tests {
    use super::*;

    /// #477, #1287: the default view offers each view once, the size of icons and pictures
    /// beside it, and stores a pick in the two settings the file always had room for.
    #[test]
    fn the_default_view_offers_every_view_and_stores_in_two_settings() {
        let options = default_view_options();
        let values: Vec<DefaultView> = options.iter().map(|(v, _)| *v).collect();
        assert_eq!(
            values,
            [
                DefaultView::Details,
                DefaultView::List,
                DefaultView::Icons,
                DefaultView::Columns,
                DefaultView::Photos,
            ]
        );
        let mut labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
        assert!(labels.iter().all(|l| !l.is_empty()));
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), 5, "five different labels");
        let sized: Vec<DefaultView> = values.into_iter().filter(|v| v.sized()).collect();
        assert_eq!(sized, [DefaultView::Icons, DefaultView::Photos]);
        // Every view leaves the size as it was, so it is there again when icons are picked.
        for view in [
            DefaultView::Details,
            DefaultView::List,
            DefaultView::Columns,
            DefaultView::Photos,
            DefaultView::Icons,
        ] {
            let mut s = Settings {
                default_icon_size: IconSize::MEDIUM,
                ..Settings::default()
            };
            view.store(&mut s);
            assert_eq!(s.default_icon_size, IconSize::MEDIUM);
            assert_eq!(DefaultView::of(&s), view);
        }
        // The size in words: the icons' name, or the pictures' width.
        let mut s = Settings {
            default_view: ViewMode::Icons,
            default_icon_size: IconSize::SMALL,
            ..Settings::default()
        };
        assert_eq!(default_size_label(&s), IconSize::SMALL.label());
        s.default_view = ViewMode::Photos;
        assert_eq!(default_size_label(&s), IconSize::SMALL.photo_label());
    }

    /// Icons at a size of their own (#1287), and pictures at one (#1737): the dropdown still shows
    /// the view, and picking it again keeps the size.
    #[test]
    fn a_default_size_of_its_own_still_shows_its_view() {
        let options = default_view_options();
        for view in [ViewMode::Icons, ViewMode::Photos] {
            let mut s = Settings {
                default_view: view,
                default_icon_size: IconSize::from_px(120.),
                ..Settings::default()
            };
            let shown = DefaultView::of(&s);
            assert!(
                options.iter().any(|(v, _)| *v == shown),
                "{view:?} at 120 px is one of the choices"
            );
            shown.store(&mut s);
            assert_eq!(
                (s.default_view, s.default_icon_size),
                (view, IconSize::from_px(120.))
            );
        }
    }

    /// A settings file from before the sizes were offered holds the view only: icons open at the
    /// size they always had.
    #[test]
    fn a_file_without_a_size_keeps_large_icons() {
        let old = serde_json::json!({
            "default_view": serde_json::to_value(ViewMode::Icons).expect("a view serializes"),
        });
        let s: Settings = serde_json::from_value(old).expect("an older file reads");
        assert_eq!(DefaultView::of(&s), DefaultView::Icons);
        assert_eq!(s.default_icon_size, IconSize::LARGE);
    }
}

#[cfg(test)]
mod group_tests {
    use super::super::registry;
    use super::*;
    use crate::explorer::groups::Grouping;
    use arke_core::SortColumn;

    /// #1748, #1749: the default grouping offers what the toolbar's "Group by" does: the same
    /// list, with every column a folder can be sorted by, and folders as a group of their own
    /// last.
    #[test]
    fn the_default_grouping_offers_the_toolbars_choices() {
        let options = group_options();
        let picks: Vec<GroupPick> = options.iter().map(|(p, _)| *p).collect();
        assert_eq!(picks, group_picks(&SORT_COLUMNS));
        assert_eq!(&picks[..2], [GroupPick::Off, GroupPick::BySort]);
        assert_eq!(picks.last(), Some(&GroupPick::FoldersOwn));
        for column in SORT_COLUMNS {
            let times = picks
                .iter()
                .filter(|p| **p == GroupPick::By(column))
                .count();
            assert_eq!(times, 1, "{column:?} once");
        }
        let mut labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
        assert!(labels.iter().all(|l| !l.is_empty()));
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), options.len(), "different words for each");
    }

    /// Each pick is stored in `group_rows` (what an older version reads) and `group_by`, and
    /// read back; not grouped keeps the column, and folders as a group of their own is a switch.
    #[test]
    fn a_pick_is_stored_and_read_back() {
        let mut s = Settings::default();
        assert_eq!(group_pick_of(&s), GroupPick::Off);
        for column in SORT_COLUMNS {
            store_group_pick(&mut s, GroupPick::By(column));
            assert!(s.group_rows, "an older version sees it on");
            assert_eq!(group_pick_of(&s), GroupPick::By(column));
            assert_eq!(s.default_grouping().by, Some(column));
        }
        store_group_pick(&mut s, GroupPick::BySort);
        assert_eq!((s.group_rows, s.group_by), (true, None));
        assert_eq!(group_pick_of(&s), GroupPick::BySort);

        store_group_pick(&mut s, GroupPick::By(SortColumn::Size));
        store_group_pick(&mut s, GroupPick::Off);
        assert_eq!(group_pick_of(&s), GroupPick::Off);
        assert_eq!(s.group_by, Some(SortBy::Size), "the column is kept");
        let off = Grouping {
            on: false,
            by: None,
            folders_own: false,
        };
        assert_eq!(
            s.default_grouping(),
            off,
            "but it only counts while grouped"
        );
        store_group_pick(&mut s, GroupPick::By(SortColumn::Size));
        assert_eq!(s.default_grouping().by, Some(SortColumn::Size));

        store_group_pick(&mut s, GroupPick::FoldersOwn);
        assert!(s.group_folders_own && s.default_grouping().folders_own);
        assert_eq!(
            group_pick_of(&s),
            GroupPick::By(SortColumn::Size),
            "not an alternative"
        );
        store_group_pick(&mut s, GroupPick::FoldersOwn);
        assert!(!s.group_folders_own);
    }

    /// #1814: folders as a group of their own can be picked in Settings where the toolbar offers
    /// it for a folder with the same sort and grouping: by name or a date, not by size or type,
    /// and not while not grouped. By the sort's column it stays, whatever the default sort is.
    #[test]
    fn folders_as_their_own_group_is_offered_where_it_counts() {
        let mut s = Settings::default();
        assert!(!folders_own_counts(&s), "not grouped");
        for column in SORT_COLUMNS {
            store_group_pick(&mut s, GroupPick::By(column));
            let joins = matches!(
                column,
                SortColumn::Name | SortColumn::Modified | SortColumn::Created
            );
            assert_eq!(folders_own_counts(&s), joins, "{column:?}");
            assert_eq!(
                folders_own_counts(&s),
                s.default_grouping().folders_own_counts(&s.default_sort()),
                "{column:?}: as the toolbar"
            );
        }
        store_group_pick(&mut s, GroupPick::BySort);
        assert!(folders_own_counts(&s));
        s.sort_by = SortBy::Size;
        assert!(
            folders_own_counts(&s),
            "a folder may be sorted by something else"
        );
        store_group_pick(&mut s, GroupPick::Off);
        assert!(!folders_own_counts(&s));
    }

    /// The row is marked as changed by any of its three settings, not by the column left behind
    /// while not grouped, and "Reset to default" puts all three back.
    #[test]
    fn the_row_is_marked_changed_and_resets() {
        let row = registry::find("group-rows").expect("the row");
        let defaults = Settings::default();
        assert!(!row.modified(&defaults));

        let mut s = Settings::default();
        store_group_pick(&mut s, GroupPick::By(SortColumn::Type));
        store_group_pick(&mut s, GroupPick::Off);
        assert!(
            !row.modified(&s),
            "off, with a column left over, is the default"
        );
        store_group_pick(&mut s, GroupPick::BySort);
        assert!(row.modified(&s));
        store_group_pick(&mut s, GroupPick::By(SortColumn::Type));
        assert!(row.modified(&s));
        let mut own = Settings::default();
        store_group_pick(&mut own, GroupPick::FoldersOwn);
        assert!(row.modified(&own), "folders as their own group alone");

        // The words "Reset to default" shows.
        store_group_pick(&mut s, GroupPick::FoldersOwn);
        let words = (row.value().expect("holds a value").words)(&s);
        assert!(
            words.contains(&*GroupPick::By(SortColumn::Type).label()),
            "{words}"
        );
        assert!(words.contains(&*GroupPick::FoldersOwn.label()), "{words}");

        registry::copy_rows(&[row], &mut s, &defaults);
        assert!(!row.modified(&s));
        assert_eq!(
            (s.group_rows, s.group_by, s.group_folders_own),
            (false, None, false)
        );
    }
}
