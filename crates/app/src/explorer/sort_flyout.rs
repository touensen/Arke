// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Sort button and the parts of its flyout that aren't about folders: a folder's
//! (`sortopts.rs`) and the Recycle Bin's (`recycle_bin/sort.rs`, #1042) are drawn from these, each
//! with its own choices. The button with the flyout under it; the heading with the two directions
//! at its end; the track of columns, two in a row; the panel they are in and its width; and how
//! the keyboard goes through choices side by side.

use std::borrow::Cow;

use gpui::{
    AnyElement, ClickEvent, Context, Div, ElementId, MouseButton, MouseDownEvent, Pixels,
    ScrollHandle, Stateful, Window, anchored, deferred, div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::Explorer;
use super::toolbar::{Mark, ToolbarStop as _, step_through};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::motion::Leaving;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// The Sort button's id, also in the row it is in (see `toolbar.rs`).
pub(crate) const SORT_BUTTON: &str = "sort-options";

/// The flyout's narrowest and widest, at 100%: in between, as wide as its longest row needs.
pub(crate) const FLYOUT_W: (f32, f32) = (260., 400.);

/// How many columns are side by side in a row of the track of them.
const ACROSS: usize = 2;

/// What a page does with a choice picked in its flyout.
pub(crate) type Pick<V, C> = fn(&mut V, C, &mut Window, &mut Context<V>);

/// What a page does when the button is pressed.
type Press<V> = fn(&mut V, &mut Window, &mut Context<V>);

// ───────────────────────── The keyboard ─────────────────────────

/// Which choices drawn side by side a choice is one of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Track {
    Direction,
    /// The columns, the flyout's or the submenu's.
    Columns,
    Grouping,
    Folders,
}

/// A choice of a flyout, as the keyboard goes through them.
pub(crate) trait FlyoutChoice: Copy {
    /// The choices side by side it is one of; `None`: it has a row to itself.
    fn track(self) -> Option<Track>;
}

/// The row side by side that the choice `at` of `choices` is in, if it is in one: its track, and
/// which row of the track of columns.
pub(super) fn side_by_side<C: FlyoutChoice>(choices: &[C], at: usize) -> Option<(Track, usize)> {
    let track = choices.get(at)?.track()?;
    let row = if track == Track::Columns {
        let first = choices
            .iter()
            .position(|c| c.track() == Some(Track::Columns))?;
        (at - first) / ACROSS
    } else {
        0
    };
    Some((track, row))
}

/// The first choice of the row side by side that the choice `at` of `choices` is in.
pub(super) fn row_start<C: FlyoutChoice>(choices: &[C], at: usize) -> usize {
    let row = side_by_side(choices, at);
    (0..=at)
        .rev()
        .take_while(|ix| side_by_side(choices, *ix) == row)
        .last()
        .unwrap_or(at)
}

/// Up or Down from choice `at` of `choices`: choices side by side are one row, entered on the one
/// in use (`on`). Among the columns it goes straight up and down, and into them on the first of
/// the row. The ends don't wrap round.
pub(super) fn step_rows<C: FlyoutChoice>(
    choices: &[C],
    at: usize,
    down: bool,
    on: &dyn Fn(C) -> bool,
) -> usize {
    let here = side_by_side(choices, at);
    let other = |ix: &usize| here.is_none() || side_by_side(choices, *ix) != here;
    let to = if down {
        (at + 1..choices.len()).find(other)
    } else {
        (0..at).rev().find(other)
    };
    let Some(to) = to else {
        return at;
    };
    let entered = side_by_side(choices, to);
    let in_row = |ix: &usize| side_by_side(choices, *ix) == entered;
    match entered {
        None => to,
        Some((Track::Columns, _)) => {
            let across = match here {
                Some((Track::Columns, _)) => at - row_start(choices, at),
                _ => 0,
            };
            let first = row_start(choices, to);
            // The last row may have no column there.
            Some(first + across).filter(in_row).unwrap_or(first)
        }
        Some(_) => (0..choices.len())
            .find(|ix| in_row(ix) && on(choices[*ix]))
            .unwrap_or(to),
    }
}

/// Left or Right (`right`) from choice `at` of `choices`: the one beside it in its row, if any.
pub(super) fn step_beside<C: FlyoutChoice>(choices: &[C], at: usize, right: bool) -> Option<usize> {
    let row = side_by_side(choices, at)?;
    let to = if right { at + 1 } else { at.checked_sub(1)? };
    (side_by_side(choices, to) == Some(row)).then_some(to)
}

/// Where `key` (with `shift`) takes the keyboard from choice `at` of `choices`, in a flyout of
/// nothing but choices; `None` for a key it has no use for. `on`: whether a choice is in use.
pub(crate) fn flyout_step<C: FlyoutChoice>(
    choices: &[C],
    at: usize,
    (key, shift): (&str, bool),
    on: &dyn Fn(C) -> bool,
) -> Option<usize> {
    let last = choices.len().checked_sub(1)?;
    let at = at.min(last);
    match (key, shift) {
        ("up" | "down", false) => Some(step_rows(choices, at, key == "down", on)),
        ("left" | "right", false) => Some(step_beside(choices, at, key == "right").unwrap_or(at)),
        _ => step_through((key, shift), at, last),
    }
}

// ───────────────────────── The button ─────────────────────────

/// The Sort button with the flyout under it. Beside the sort icon, a small arrow shows the
/// direction, as in the column headers. `open` and `closing`: whether the flyout is open, or just
/// closed and fading out; `panel`: the flyout, in either case. `press`: a press on the button, or
/// outside the flyout while it is open; `by_key`: the button from the keyboard or a screen reader.
pub(crate) fn sort_control<V: 'static>(
    ascending: bool,
    (open, closing): (bool, Option<&Leaving<()>>),
    press: Press<V>,
    by_key: Press<V>,
    panel: Option<AnyElement>,
    window: &Window,
    cx: &Context<V>,
) -> AnyElement {
    // Up for ascending, as the header's arrow.
    let turn = if ascending {
        -std::f32::consts::FRAC_PI_2
    } else {
        std::f32::consts::FRAC_PI_2
    };
    let color = if open {
        theme::text()
    } else {
        theme::text_subtle()
    };
    let arrow = svg()
        .path(Icon::ChevronRight.path())
        .size(theme::icon_sm())
        .flex_none()
        .text_color(color)
        .with_transformation(gpui::Transformation::rotate(gpui::radians(turn)));
    let button = div()
        .id(SORT_BUTTON)
        .debug_selector(|| SORT_BUTTON.to_owned())
        .a11y_button(t!("view.sort"))
        .a11y_open_close(open, cx.entity().downgrade(), by_key)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(theme::s_2())
        .h(theme::h_ctl_sm())
        .px(theme::s_6())
        .rounded(theme::r_8())
        .cursor_pointer()
        .when(open, |d| d.bg(theme::wash_strong()))
        .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
        .child(
            svg()
                .path(Icon::Sort.path())
                .size(theme::icon())
                .flex_none()
                .text_color(color),
        )
        .child(arrow)
        // Opens on press, like a menu; the scrim closes it again.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                press(this, window, cx);
            }),
        )
        .toolbar_menu(SORT_BUTTON, {
            let this = cx.entity().downgrade();
            move |window, cx| {
                let _ = this.update(cx, |this, cx| by_key(this, window, cx));
            }
        })
        .when(!open, |d| d.tooltip_below(t!("view.sort")));
    let root = div().relative().flex_none().child(button);
    let Some(panel) = panel else {
        return root.into_any_element();
    };
    let panel = div().child(panel);
    if open {
        let viewport = window.viewport_size();
        let scrim = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("sort-options-scrim")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            press(this, window, cx);
                        }),
                    ),
            ),
        )
        .with_priority(1);
        let panel = crate::motion::appear(panel, "sort-options-appear", 0., -crate::motion::NUDGE);
        root.child(scrim)
            .child(Explorer::view_options_flyout(panel))
            .into_any_element()
    } else if let Some(ghost) = closing {
        let panel = crate::motion::leave(
            panel,
            ghost.id("sort-options-leave"),
            0.,
            -crate::motion::NUDGE,
        );
        root.child(Explorer::view_options_flyout(panel))
            .into_any_element()
    } else {
        root.into_any_element()
    }
}

// ───────────────────────── The flyout's parts ─────────────────────────

/// A column or a box as drawn: its element id, test selector, name and what picking it does.
pub(crate) struct ChoiceRow<C> {
    pub(crate) id: ElementId,
    pub(crate) selector: String,
    pub(crate) label: Cow<'static, str>,
    pub(crate) choice: C,
}

/// How the choices are drawn now: which are in use, and which one the keyboard is on.
pub(crate) struct Looks<'a, C> {
    pub(crate) on: &'a dyn Fn(C) -> bool,
    pub(crate) mark: &'a dyn Fn(C) -> Mark,
}

/// The flyout as a screen reader is told it: one dialog, whatever it holds.
pub(crate) fn sort_dialog() -> Stateful<Div> {
    div()
        .id("sort-options-panel")
        .a11y(gpui::Role::Dialog, t!("view.sort"))
        .relative()
}

/// The first heading, "Sort by", with the `directions` ([`direction_track`]) at its end.
pub(crate) fn sort_heading(directions: Stateful<Div>) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_8())
        .child(
            heading("sort-heading", t!("settings.sort_by"))
                .flex_1()
                .ml(theme::s_8()),
        )
        .child(directions)
        .into_any_element()
}

/// Ascending and Descending (`choices`): an arrow up and one down, side by side at the end of the
/// first heading; a tooltip and screen readers have their names.
pub(crate) fn direction_track<C: Copy + 'static, V: 'static>(
    [up, down]: [C; 2],
    looks: &Looks<'_, C>,
    pick: Pick<V, C>,
    cx: &Context<V>,
) -> Stateful<Div> {
    let named = [
        (up, "sort-ascending", t!("settings.ascending"), 0.),
        (
            down,
            "sort-descending",
            t!("settings.descending"),
            std::f32::consts::PI,
        ),
    ];
    let buttons = named.map(|(choice, key, label, turn)| {
        let on = (looks.on)(choice);
        let (claim, ring) = (looks.mark)(choice);
        div()
            .id(key)
            .debug_selector(move || key.to_owned())
            .a11y(gpui::Role::RadioButton, label.clone())
            .aria_toggled(crate::a11y::toggled(on))
            .when(
                claim,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .flex()
            .items_center()
            .justify_center()
            .h(theme::h_ctl_xs())
            .px(theme::s_8())
            .cursor_pointer()
            .map(|d| crate::components::segment(d, on, theme::text_muted()))
            .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
            .when(ring, |d| d.shadow(crate::theme::focus_ring()))
            .child(
                svg()
                    .path(Icon::ArrowUp.path())
                    .size(theme::icon_sm())
                    .flex_none()
                    .text_color(if on {
                        theme::text()
                    } else {
                        theme::text_subtle()
                    })
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(turn))),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                pick(this, choice, window, cx);
            }))
            .tooltip(crate::workspace::tooltip(label.into_owned()))
    });
    track("sort-direction")
        .a11y(gpui::Role::Group, t!("settings.sort_direction"))
        .mr(theme::s_8())
        .children(buttons)
}

/// The columns, two in a row in one track as wide as `room`, the one in use raised as in the other
/// tracks, and in bold: to sort by in the flyout, to group by in a folder's submenu. A name too
/// long for its half ends in "…" and shows whole in a tooltip.
pub(crate) fn column_track<C: Copy + 'static, V: 'static>(
    id: &'static str,
    columns: impl Iterator<Item = ChoiceRow<C>>,
    room: Pixels,
    looks: &Looks<'_, C>,
    pick: Pick<V, C>,
    window: &Window,
    cx: &Context<V>,
) -> Stateful<Div> {
    // Each has half the track, less its padding, the gap between them and their own padding.
    let text_room = (room - theme::s_2() * 3.) * 0.5 - theme::s_8() * 2.;
    let cell = |column: ChoiceRow<C>| {
        let ChoiceRow {
            id,
            selector,
            label,
            choice,
        } = column;
        let on = (looks.on)(choice);
        let weight = if on {
            theme::FW_STRONG
        } else {
            theme::fw_text()
        };
        let cut = super::details::text_width(window, &label, theme::fs_13(), weight) > text_room;
        let tip = cut.then(|| label.to_string());
        super::viewopts::text_segment(
            (id, selector, label),
            on,
            (looks.mark)(choice),
            theme::h_ctl_sm(),
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                pick(this, choice, window, cx);
            }),
        )
        .justify_start()
        .px(theme::s_8())
        .text_size(theme::fs_13())
        .text_color(theme::text())
        .font_weight(weight)
        .when(on, |d| d.bg(theme::segment_thumb_on_overlay()))
        .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
    };
    let mut cells = columns.map(cell).peekable();
    let mut rows: Vec<Div> = Vec::new();
    while cells.peek().is_some() {
        let row: Vec<_> = cells.by_ref().take(ACROSS).collect();
        // One alone in the last row stays as wide as the others.
        let empty = (row.len()..ACROSS).map(|_| div().flex_1());
        rows.push(div().flex().gap(theme::s_2()).children(row).children(empty));
    }
    wide_track(id).flex_col().children(rows)
}

/// What the flyout's width holds besides its rows' content: its own padding and theirs.
pub(crate) fn around_rows() -> Pixels {
    theme::s_8() * 4.
}

/// The width of a panel whose rows are as wide as `rows`, between `narrowest` and `widest` (at
/// 100%).
pub(crate) fn panel_width(rows: Pixels, (narrowest, widest): (f32, f32)) -> Pixels {
    (around_rows() + rows).clamp(
        theme::width_for_text(narrowest),
        theme::width_for_text(widest),
    )
}

/// How wide the track of the columns named `labels` is when no name is cut, in bold as the one in
/// use is.
pub(crate) fn columns_width(
    labels: impl Iterator<Item = Cow<'static, str>>,
    window: &Window,
) -> Pixels {
    let widest = labels
        .map(|label| super::details::text_width(window, &label, theme::fs_13(), theme::FW_STRONG))
        .max()
        .unwrap_or_default();
    (widest.ceil() + px(1.) + theme::s_8() * 2.) * 2. + theme::s_2() * 3.
}

/// A panel of the flyout or of a folder's submenu, `width` wide. Its rows scroll in `scroll` in a
/// window too low for them.
pub(crate) fn surface(
    id: &'static str,
    width: Pixels,
    scroll: &ScrollHandle,
    rows: Vec<AnyElement>,
    window: &Window,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .occlude()
        .relative()
        .w(width)
        .max_h(window.viewport_size().height - theme::s_8() * 2.)
        .p(theme::s_8())
        .flex()
        .flex_col()
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_3())
        .text_size(theme::fs_14())
        .text_color(theme::text())
        .child(
            div()
                .id("rows")
                .min_h_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .overflow_y_scroll()
                .track_scroll(scroll)
                .children(rows),
        )
}

/// A track for choices.
fn track(id: &'static str) -> Stateful<Div> {
    crate::components::Segmented::new()
        .into_div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
}

/// A track from one edge of the flyout's rows to the other.
pub(super) fn wide_track(id: &'static str) -> Stateful<Div> {
    track(id).mx(theme::s_8()).mt(theme::s_2())
}

/// A heading of the flyout.
pub(super) fn heading(id: &'static str, text: Cow<'static, str>) -> Div {
    div()
        .debug_selector(move || id.to_owned())
        .min_w_0()
        .truncate()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(text.into_owned())
}
