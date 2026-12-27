// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Layout math for the explorer pane, kept free of gpui state so it can be unit tested:
//!
//! - the Details columns' geometry ([`columns`]),
//! - whether the preview pane fits ([`fit`]),
//! - the preview pane's width for a window size, or the width the user dragged it to
//!   ([`preview_width`]), and how wide it may be dragged ([`preview_room`]),
//! - how wide a split tab's shared preview is ([`shared_preview`]),
//! - how wide the column view's columns may be dragged ([`parent_room`], [`current_room`]), and
//!   how many levels stay beside the parent ([`levels_beside`]),
//! - which breadcrumb segments collapse into "…" ([`collapse_crumbs`]),
//! - how wide the title row's search box is ([`search_width`]).
//!
//! Details columns work like File Explorer's: laid out left to right from Name, each with its own
//! width (Name too). What's right of the last column is blank list background; when the columns
//! are wider than the pane, the list scrolls sideways instead of dropping any.

use std::ops::Range;

use gpui::{Pixels, px};

use crate::prefs::Col;
use crate::theme;

/// The narrowest list the preview pane leaves: room for a name this wide and the Size column.
/// Below that the preview pane narrows and then hides.
pub(super) fn name_min() -> gpui::Pixels {
    crate::theme::scaled_px(200.)
}
/// Preview pane width bounds; in between it takes [`PREVIEW_SHARE`] of the window.
pub(super) fn preview_w_min() -> gpui::Pixels {
    crate::theme::scaled_px(280.)
}
pub(super) fn preview_w_max() -> gpui::Pixels {
    crate::theme::scaled_px(380.)
}
/// Share of the window width the preview pane takes between its bounds.
const PREVIEW_SHARE: f32 = 0.22;
/// Narrowest the preview pane gets when squeezed by a narrow pane; below this it's hidden instead.
/// Also the narrowest it can be dragged.
pub(super) fn preview_min() -> gpui::Pixels {
    crate::theme::scaled_px(220.)
}
/// Widest the preview pane can be dragged (the list keeps its own minimum on top of this).
pub(super) fn preview_drag_max() -> gpui::Pixels {
    crate::theme::scaled_px(960.)
}
/// Details row padding: left and right (the last column keeps this much air before its divider).
pub(super) fn row_pad_l() -> Pixels {
    theme::s_12()
}
pub(super) fn row_pad_r() -> Pixels {
    theme::s_16()
}
/// Gap between Details columns. A column's divider sits in the middle of the gap after it.
pub(super) fn col_gap() -> Pixels {
    theme::s_12()
}
/// Blank strip right of the columns, even when they fill the pane or scroll: there's always empty
/// space beside the rows to right-click for the folder menu or to start a marquee.
pub(super) fn list_gutter() -> Pixels {
    theme::s_24()
}
/// Horizontal space a Details row can't use for columns: [`paper_margin()`], the list's left
/// inset ([`theme::list_inset()`]) and right padding (8), [`list_gutter()`], the row's padding
/// ([`row_pad_l()`] + [`row_pad_r()`]), and the icon with its gap. At standard spacing this is
/// what it was before the inset (#448): the inset took the place of 8 px once counted as a left
/// margin the paper doesn't have.
pub(super) fn row_chrome() -> Pixels {
    paper_margin() + theme::list_inset() + theme::scaled_px(8. + 24. + 12. + 16. + 16. + 12.)
}
/// What a pane's box loses before its rows: [`paper_margin()`], the list's left inset and right
/// padding, and [`list_gutter()`].
pub(super) fn list_chrome() -> Pixels {
    paper_margin() + theme::list_inset() + theme::scaled_px(8. + 24.)
}
/// The paper's right margin (its left edge touches the sidebar or the split divider): a pane's
/// box less this is the list and the preview pane.
pub(super) fn paper_margin() -> Pixels {
    theme::paper_gap()
}
/// Column view: narrowest a column can be dragged, and the bounds of fitting one to its names.
pub(super) fn view_column_min() -> gpui::Pixels {
    crate::theme::scaled_px(160.)
}
pub(super) fn view_column_fit_max() -> gpui::Pixels {
    crate::theme::scaled_px(600.)
}

/// A Details row's geometry: the Name column's width (its checkbox, tree indent and icon
/// included) and the whole row's, padding included. Rows, their selection wash and the header
/// span exactly [`Self::row`]; the list is blank background after that.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Columns {
    pub(super) name: Pixels,
    pub(super) row: Pixels,
}

/// The Details columns in a list with `room` for rows (the pane less [`list_chrome()`]). `name` is
/// the width the user gave the Name column; until then it takes what the other columns
/// (`others`, left to right, as shown and sized) leave, kept between [`theme::col_name()`] and
/// [`theme::col_name_max()`] so it's roomy in a wide window without pushing the other columns far
/// away. So Name gives way first when the pane narrows (the preview pane widens, a column is
/// switched on or sized wider); only once it's at its minimum do the columns scroll.
pub(super) fn columns(room: Pixels, name: Option<Pixels>, others: &[Pixels]) -> Columns {
    let rest = others.iter().fold(px(0.), |sum, w| sum + col_gap() + *w);
    let pad = row_pad_l() + row_pad_r();
    let name =
        name.unwrap_or_else(|| (room - pad - rest).clamp(theme::col_name(), theme::col_name_max()));
    Columns {
        name,
        row: pad + name + rest,
    }
}

/// Whether the preview pane fits at the current width, decided before each render. In a narrow
/// pane it narrows (down to [`preview_min()`]) and then hides so the list keeps its minimum; the
/// Details columns keep their widths and scroll sideways instead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Fit {
    /// Preview pane, or the column view's preview column, when switched on.
    pub(super) preview: bool,
    /// Width of the preview pane when shown.
    pub(super) preview_w: Pixels,
}

impl Default for Fit {
    fn default() -> Self {
        Self {
            preview: true,
            preview_w: preview_w_min(),
        }
    }
}

/// Everything [`fit`] needs about the pane and the visible columns.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a flat snapshot of independent view flags, read once by `fit`"
)]
pub(super) struct FitInput {
    /// The pane's full width (window minus sidebar, times the split share).
    pub(super) bar: Pixels,
    /// The whole window's width (the preview pane scales with it).
    pub(super) window: Pixels,
    /// Details view outside search.
    pub(super) details: bool,
    pub(super) checkboxes: bool,
    /// Column view: a fixed parent column instead of Details columns.
    pub(super) columns_view: bool,
    /// Search results: fixed location, modified and size columns.
    pub(super) search: bool,
    /// Preview pane (or the column view's preview column) is switched on.
    pub(super) wants_preview: bool,
    /// Width the user dragged the preview pane to (`None`: automatic, see [`preview_width`]).
    pub(super) preview_user: Option<Pixels>,
    /// The `bar` the dragged width was set in (`None`: not known, the width is taken as it is).
    pub(super) preview_room: Option<Pixels>,
    /// Width of the parent column in column view.
    pub(super) parent_w: Pixels,
    /// Column view: the width the user gave the current folder's column (`None`: it fills what
    /// the preview leaves). Set, the preview takes the rest instead.
    pub(super) current_w: Option<Pixels>,
    /// Location column in search results.
    pub(super) location_w: Pixels,
    /// Each Details column's width, by [`Col`] (`None` when switched off; Name is ignored).
    pub(super) col_w: [Option<Pixels>; Col::ALL.len()],
    /// Width the user gave the Name column (`None`: it takes what is left, at least
    /// [`theme::col_name()`]).
    pub(super) name_w: Option<Pixels>,
}

/// Preview pane width for a window `window` wide. Automatic (`user` is `None`): 22 % of the
/// window, kept between 280 and 380 px so it neither crowds a laptop screen nor turns into a
/// billboard on a wide monitor. Dragged: that width, between [`preview_min()`] and
/// [`preview_drag_max()`]. Either way [`fit`] may still squeeze or hide it in a narrow pane.
pub(super) fn preview_width(window: Pixels, user: Option<Pixels>) -> Pixels {
    user.map_or_else(
        || (window * PREVIEW_SHARE).clamp(preview_w_min(), preview_w_max()),
        |w| w.clamp(preview_min(), preview_drag_max()),
    )
}

/// The width the user dragged the preview to, for a room `now` wide: kept as a share of the room
/// it was dragged in `was`, so the list and the preview shrink and grow together as the window
/// changes, and back in the same room it is exactly the width dragged. Without the room (a width
/// saved before it was kept) the width is taken as it is.
pub(super) fn user_width(user: Option<Pixels>, was: Option<Pixels>, now: Pixels) -> Option<Pixels> {
    let width = user?;
    match was {
        Some(was) if was > px(0.) && (now - was).abs() >= px(1.) => Some(width * (now / was)),
        _ => Some(width),
    }
}

/// Widest the preview pane can be dragged in this pane: whatever the list leaves at its minimum
/// ([`bare_list`]), up to [`preview_drag_max()`]. Never below [`preview_min()`], so a drag in a
/// cramped pane still has a valid range. Not what the list's columns want: a folder with wide
/// columns (a wide Name, extra columns) left no room at all, and its pane couldn't be widened
/// (#1684); the columns scroll instead.
pub(super) fn preview_room(input: &FitInput) -> Pixels {
    (input.bar - list_min(input)).clamp(preview_min(), preview_drag_max())
}

/// The list width that shows every column in full (#1006): row chrome, the Name column (the
/// user's width, else its minimum) and each other column with its gap. The preview pane gives
/// up width down to [`preview_min()`] to leave the list this much; only then does the list
/// shrink, towards [`list_min`]. Grid and column view have no such columns: [`list_min`].
fn list_want(input: &FitInput) -> Pixels {
    let min = list_min(input);
    if input.columns_view || !(input.details || input.search) {
        return min;
    }
    let gap = col_gap();
    let width = |col: Col| input.col_w[col as usize];
    let rest = if input.search {
        let modified = width(Col::Modified).unwrap_or_else(theme::col_modified);
        let size = width(Col::Size).unwrap_or_else(theme::col_size);
        gap * 3. + input.location_w + modified + size
    } else {
        Col::ALL
            .iter()
            .filter(|col| **col != Col::Name)
            .filter_map(|col| width(*col))
            .fold(px(0.), |sum, w| sum + gap + w)
    };
    let name = input.name_w.unwrap_or_else(theme::col_name);
    (list_chrome() + row_pad_l() + row_pad_r() + name + rest).max(min)
}

/// Width the preview pane is shown at in `bar` for a stored width `stored`, and whether the pane
/// fits at all: it gives up width first, down to [`preview_min()`], so the list keeps `want`
/// (all its columns); only then does the list shrink, down to `min`, and when even that doesn't
/// fit beside the narrowest preview the pane hides. The stored width isn't touched: a wider
/// pane returns to it. Pure arithmetic on widths.
fn preview_shown(bar: Pixels, stored: Pixels, want: Pixels, min: Pixels) -> Option<Pixels> {
    let cap = (bar - want).max(preview_min());
    let shown = stored.min(cap);
    (bar - shown >= min).then_some(shown)
}

/// The narrowest list the preview pane leaves: row chrome, a name [`name_min()`] wide and the Size
/// column (search: its fixed columns; column view: the parent column). Wider columns scroll.
fn list_min(input: &FitInput) -> Pixels {
    let gap = col_gap();
    let width = |col: Col| input.col_w[col as usize];
    let mut fixed = row_chrome() + name_min();
    if input.checkboxes {
        fixed += theme::icon() + gap;
    }
    // Search modified/size are always shown; fall back to the default widths if switched off.
    if input.columns_view {
        // A current folder column the user made narrower than that is its own minimum.
        if let Some(current) = input.current_w {
            fixed = fixed.min(paper_margin() + current);
        }
        fixed += input.parent_w;
    } else if input.search {
        let modified = width(Col::Modified).unwrap_or_else(theme::col_modified);
        let size = width(Col::Size).unwrap_or_else(theme::col_size);
        fixed += gap * 3. + input.location_w + modified + size;
    } else if input.details
        && let Some(size) = width(Col::Size)
    {
        fixed += gap + size;
    }
    fixed
}

/// Decides whether and how wide the preview pane shows (see [`Fit`]).
pub(super) fn fit(input: &FitInput) -> Fit {
    let list = list_min(input);
    let preview_w = match input.current_w {
        // Like Finder's last column: the sized columns keep their widths, the preview gets the
        // rest (so the current column comes out exactly as wide as the user made it).
        Some(current) if input.columns_view => {
            (input.bar - paper_margin() - input.parent_w - current).max(preview_min())
        }
        _ => preview_width(
            input.window,
            user_width(input.preview_user, input.preview_room, input.bar),
        ),
    };
    // The automatic width gives way to the list's columns. A width the user dragged to is kept
    // as a share of the room: the list shrinks with it down to its minimum, then only the
    // preview does, and it hides once it would be narrower than its own minimum (#1684).
    let want = if input.preview_user.is_some() {
        list
    } else {
        list_want(input)
    };
    if input.wants_preview
        && let Some(shown) = preview_shown(input.bar, preview_w, want, list)
    {
        // Narrower pane: the preview gives up width first, then the list (#1006).
        return Fit {
            preview: true,
            preview_w: shown,
        };
    }
    Fit {
        preview: false,
        preview_w,
    }
}

/// Space between the right pane's paper and a split tab's shared preview.
pub(crate) fn shared_gap() -> gpui::Pixels {
    theme::paper_gap()
}

/// A split tab's preview: one for the whole tab, at its right end after both panes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SharedPreview {
    /// Width of the preview.
    pub(crate) width: Pixels,
    /// Widest it may be dragged before a pane would get narrower than its bare list.
    pub(crate) room: Pixels,
    /// The room it was laid out in (the panes' width): what a dragged width is kept a share of.
    pub(crate) content: Pixels,
}

impl SharedPreview {
    /// Room the preview takes at the right end of the tab, its gap to the right pane included.
    pub(crate) fn reserve(self) -> Pixels {
        self.width + shared_gap()
    }
}

/// The shared preview of a split tab `content` wide (the window minus the sidebar) in a window
/// `window` wide. `ratio` is the left pane's share of what the preview leaves and `mins` each
/// pane's narrowest list ([`list_min`]) and `wants` what shows each pane's columns in full
/// ([`list_want`]). Like one pane's preview in [`fit`]: it gives up width first, down to
/// [`preview_min()`], to leave both panes their full columns; then the panes narrow towards
/// `mins`, and only when even that doesn't fit beside the minimum preview does it hide (`None`).
pub(crate) fn shared_preview(
    window: Pixels,
    content: Pixels,
    ratio: f32,
    mins: [Pixels; 2],
    wants: [Pixels; 2],
    user: Option<Pixels>,
    user_room: Option<Pixels>,
) -> Option<SharedPreview> {
    let user = user_width(user, user_room, content);
    let ratio = ratio.clamp(0.05, 0.95);
    let left = |w: [Pixels; 2]| (w[0] / ratio).max(w[1] / (1. - ratio));
    let hard = content - shared_gap() - left(mins);
    if hard < preview_min() {
        return None;
    }
    let room = (content - shared_gap() - left(wants))
        .max(preview_min())
        .min(hard);
    // A width the user dragged to is kept while the panes' bare lists fit, their columns
    // scrolling; the automatic one gives way to the columns. The drag range is the former
    // either way (#1684).
    let kept = if user.is_some() { hard } else { room };
    Some(SharedPreview {
        width: preview_width(window, user).min(kept),
        room: hard.min(preview_drag_max()),
        content,
    })
}

/// A pane's narrowest list: what [`fit`] leaves it before the preview pane hides.
pub(super) fn bare_list(input: &FitInput) -> Pixels {
    list_min(input)
}

/// A pane's list at the width that shows all its columns (see [`list_want`]).
pub(super) fn comfy_list(input: &FitInput) -> Pixels {
    list_want(input)
}

/// What a shown preview needs while a column view column is sized: its minimum.
fn preview_keep(input: &FitInput) -> Pixels {
    if input.wants_preview && fit(input).preview {
        preview_min()
    } else {
        px(0.)
    }
}

/// Column view: how wide the current folder's column stays before a level above the parent gets
/// room beside it: the narrowest a list may be ([`list_min`]), and no narrower than the levels.
pub(super) fn current_column_want(input: &FitInput) -> Pixels {
    let list = list_min(&FitInput {
        parent_w: px(0.),
        current_w: None,
        ..*input
    });
    (list - paper_margin()).max(input.parent_w)
}

/// Column view: how many of the `above` levels before the parent's fit whole beside it in a list
/// `list` wide, every level `step` wide, the current folder's column keeping `current`.
pub(super) fn levels_beside(list: Pixels, step: Pixels, current: Pixels, above: usize) -> usize {
    let room = list - step - current;
    if step <= px(0.) || room <= px(0.) {
        return 0;
    }
    ((room / step).floor() as usize).min(above)
}

/// Column view: widest the parent column may be dragged, so the current folder's column keeps
/// its minimum (see [`list_min`]) and a shown preview keeps [`preview_min()`].
pub(super) fn parent_room(input: &FitInput) -> Pixels {
    let others = list_min(&FitInput {
        parent_w: px(0.),
        ..*input
    });
    (input.bar - others - preview_keep(input)).max(view_column_min())
}

/// Column view: widest the current folder's column may be made, leaving a shown preview its
/// minimum.
pub(super) fn current_room(input: &FitInput) -> Pixels {
    (input.bar - paper_margin() - input.parent_w - preview_keep(input)).max(view_column_min())
}

/// Breadcrumb segments to hide behind "…" so the path fits in `avail`.
///
/// `widths` are the segments' drawn widths (each with its leading ›), `more` the width of the
/// "…" piece. All fit: `None`, every level shows. Otherwise levels are hidden from the middle
/// outwards, keeping the drive (first) and the current folder (last) and preferring to keep the
/// levels nearest the current folder: the returned range is never empty and never includes the
/// last segment. If even hiding everything between first and last doesn't fit, the drive goes too
/// ("… › current folder") and the current folder truncates. With nothing between them the drive
/// is all there is to hide.
pub(super) fn collapse_crumbs(
    widths: &[Pixels],
    avail: Pixels,
    more: Pixels,
) -> Option<Range<usize>> {
    let total: Pixels = widths.iter().fold(px(0.), |sum, w| sum + *w);
    let n = widths.len();
    if total <= avail || n < 2 {
        return None;
    }
    if n == 2 {
        return Some(0..1);
    }
    let shown = |hidden: &Range<usize>| {
        let hidden_w = widths[hidden.clone()]
            .iter()
            .fold(px(0.), |sum, w| sum + *w);
        total - hidden_w + more
    };
    // Start with the middle level (rounding towards the drive, so deeper levels survive longer).
    let mid = (n - 1) / 2;
    let mut hidden = mid.max(1)..(mid.max(1) + 1);
    let mut left_turn = true;
    while shown(&hidden) > avail {
        let left = match (hidden.start > 1, hidden.end < n - 1) {
            (false, false) => break,
            (true, false) => true,
            (false, true) => false,
            // Alternate, starting towards the drive: ancestors far from here go first.
            (true, true) => left_turn,
        };
        if left {
            hidden.start -= 1;
        } else {
            hidden.end += 1;
        }
        left_turn = !left_turn;
    }
    if shown(&hidden) > avail {
        hidden.start = 0;
    }
    Some(hidden)
}

/// Least room the current folder's name should have when it is cut short.
fn crumb_name_min() -> Pixels {
    crate::theme::scaled_px(100.)
}

/// [`collapse_crumbs`] in a bar whose blank end can give up `spare`, and whether it does: only
/// when the current folder would otherwise be cut down to a few letters (a pane of a split
/// window, D#620). In a wider bar a long name is cut short instead and the blank end stays.
pub(super) fn fit_crumbs(
    widths: &[Pixels],
    avail: Pixels,
    more: Pixels,
    spare: Pixels,
) -> (Option<Range<usize>>, bool) {
    let hide = collapse_crumbs(widths, avail, more);
    let hidden = hide.clone().unwrap_or_default();
    let before = if hide.is_some() { more } else { px(0.) };
    let shown = widths
        .iter()
        .enumerate()
        .filter(|(i, _)| !hidden.contains(i))
        .fold(before, |sum, (_, w)| sum + *w);
    if shown <= avail || avail - before >= crumb_name_min() {
        return (hide, false);
    }
    (collapse_crumbs(widths, avail + spare, more), true)
}

/// Narrowest search box that still shows its text field. Below it, an empty search box that isn't
/// in use shows only its magnifier.
pub(super) fn search_min() -> Pixels {
    crate::theme::scaled_px(120.)
}

/// What the search box in the title row is doing, which decides its width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SearchBox {
    /// Not focused; `text`: it holds a query (or a search runs).
    Idle { text: bool },
    /// Focused: grows with its text.
    Typing,
}

/// Width of the search box in `room` (the title row between its buttons). `rest`: its usual
/// width. While typing it grows with `content` (what it needs to show the text, its icon, clear
/// button and scope chip) into the rest of `room`. Zero `room` (not measured yet): the usual
/// width.
pub(super) fn search_width(
    room: Pixels,
    state: SearchBox,
    rest: Pixels,
    content: Pixels,
) -> Pixels {
    if room <= px(0.) {
        return rest;
    }
    let fitted = match state {
        SearchBox::Typing => content.max(rest).min(room),
        SearchBox::Idle { .. } => rest.min(room),
    };
    if fitted >= search_min() {
        return fitted;
    }
    match state {
        // In use: keep the field as long as there's room for it.
        SearchBox::Typing | SearchBox::Idle { text: true } => search_min().min(room),
        SearchBox::Idle { text: false } => theme::h_ctl(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_box_width_per_state() {
        let rest = px(400.);
        let idle = SearchBox::Idle { text: false };
        let with_text = SearchBox::Idle { text: true };
        let typing = SearchBox::Typing;
        let w = |room: f32, state: SearchBox, content: f32| {
            search_width(px(room), state, rest, px(content))
        };
        // A roomy row: the usual width, idle with or without text.
        assert_eq!(w(900., idle, 0.), rest);
        assert_eq!(w(900., with_text, 1200.), rest);
        // Typing grows with the text from the usual width into the room there is.
        assert_eq!(w(900., typing, 0.), rest);
        assert_eq!(w(900., typing, 300.), rest);
        assert_eq!(w(900., typing, 600.), px(600.));
        assert_eq!(w(900., typing, 1200.), px(900.));
        // A narrow row: the box takes what there is.
        assert_eq!(w(260., idle, 0.), px(260.));
        // Narrower still: an unused box folds to its magnifier, one in use keeps its minimum.
        assert_eq!(w(100., idle, 0.), theme::h_ctl());
        assert_eq!(w(100., with_text, 0.), px(100.));
        assert_eq!(w(100., typing, 900.), px(100.));
        // Not measured yet.
        assert_eq!(w(0., idle, 0.), rest);
    }

    fn input(bar: f32) -> FitInput {
        FitInput {
            bar: px(bar),
            window: px(bar) + theme::sidebar_width(),
            details: true,
            checkboxes: false,
            columns_view: false,
            search: false,
            wants_preview: false,
            preview_user: None,
            preview_room: None,
            parent_w: crate::theme::scaled_px(220.),
            current_w: None,
            location_w: theme::col_location(),
            col_w: widths(&[
                (Col::Modified, theme::col_modified()),
                (Col::Type, theme::col_type()),
                (Col::Size, theme::col_size()),
            ]),
            name_w: None,
        }
    }

    /// The list that shows every column of [`input`] in full: Name at its minimum and the
    /// Modified, Type and Size columns.
    fn comfy() -> Pixels {
        list_chrome()
            + row_pad_l()
            + row_pad_r()
            + theme::col_name()
            + others().iter().fold(px(0.), |s, w| s + col_gap() + *w)
    }

    fn widths(cols: &[(Col, Pixels)]) -> [Option<Pixels>; Col::ALL.len()] {
        let mut out = [None; Col::ALL.len()];
        for &(col, w) in cols {
            out[col as usize] = Some(w);
        }
        out
    }

    /// The narrowest list: chrome, the name's minimum and the Size column.
    fn bare() -> Pixels {
        row_chrome() + name_min() + col_gap() + theme::col_size()
    }

    fn others() -> [Pixels; 3] {
        [theme::col_modified(), theme::col_type(), theme::col_size()]
    }

    /// The preview pane scales with the window between its bounds.
    #[test]
    fn preview_width_is_a_clamped_share_of_the_window() {
        assert_eq!(
            preview_width(crate::theme::scaled_px(1000.), None),
            preview_w_min()
        );
        assert_eq!(
            preview_width(crate::theme::scaled_px(1500.), None),
            crate::theme::scaled_px(330.)
        );
        assert_eq!(
            preview_width(crate::theme::scaled_px(1936.), None),
            preview_w_max()
        );
    }

    /// A dragged width wins over the window share, within the drag bounds.
    #[test]
    fn dragged_preview_width_is_kept_within_bounds() {
        assert_eq!(
            preview_width(
                crate::theme::scaled_px(1000.),
                Some(crate::theme::scaled_px(520.))
            ),
            crate::theme::scaled_px(520.)
        );
        assert_eq!(
            preview_width(
                crate::theme::scaled_px(1000.),
                Some(crate::theme::scaled_px(50.))
            ),
            preview_min()
        );
        assert_eq!(
            preview_width(
                crate::theme::scaled_px(4000.),
                Some(crate::theme::scaled_px(5000.))
            ),
            preview_drag_max()
        );
    }

    /// A dragged pane keeps its width as far as the bare list allows, the columns scrolling
    /// (#1684); it is squeezed only beyond that, down to its minimum, and hides when not even the
    /// bare list fits beside the minimum.
    #[test]
    fn dragged_preview_keeps_its_width_down_to_the_bare_list() {
        let mut i = input(1200.);
        i.wants_preview = true;
        i.preview_user = Some(crate::theme::scaled_px(700.));
        i.bar = comfy() + crate::theme::scaled_px(700.);
        let f = fit(&i);
        assert!(
            f.preview && f.preview_w == crate::theme::scaled_px(700.),
            "{f:?}"
        );
        // Not every column fits beside it any more: it stays as dragged.
        i.bar = bare() + crate::theme::scaled_px(700.) + px(10.);
        let f = fit(&i);
        assert!(
            f.preview && f.preview_w == crate::theme::scaled_px(700.),
            "{f:?}"
        );
        // Only the bare list is left: the pane gives up the rest.
        i.bar = bare() + crate::theme::scaled_px(500.);
        let f = fit(&i);
        assert!(
            f.preview && f.preview_w == crate::theme::scaled_px(500.),
            "{f:?}"
        );
        i.bar = bare() + preview_min();
        let f = fit(&i);
        assert!(f.preview && f.preview_w == preview_min(), "{f:?}");
        i.bar = bare() + preview_min() - px(1.);
        assert!(!fit(&i).preview);
        // The stored width stays: widening the pane brings it back.
        i.bar = comfy() + crate::theme::scaled_px(700.);
        assert_eq!(fit(&i).preview_w, crate::theme::scaled_px(700.));
    }

    /// A Name column the user made wider, or an extra column, is part of what the list keeps
    /// before the automatic preview width.
    #[test]
    fn the_list_keeps_a_wide_name_before_the_preview() {
        let mut i = input(0.);
        i.wants_preview = true;
        i.window = crate::theme::scaled_px(1500.);
        i.name_w = Some(theme::col_name() + crate::theme::scaled_px(200.));
        i.bar = comfy() + crate::theme::scaled_px(200.) + crate::theme::scaled_px(330.);
        assert_eq!(fit(&i).preview_w, crate::theme::scaled_px(330.));
        i.bar = comfy() + crate::theme::scaled_px(200.) + crate::theme::scaled_px(250.);
        assert_eq!(fit(&i).preview_w, crate::theme::scaled_px(250.));
        // Search results and the grid have their own wants; the grid wants only its minimum.
        i.details = false;
        i.bar = bare() + crate::theme::scaled_px(330.);
        assert_eq!(fit(&i).preview_w, crate::theme::scaled_px(330.));
    }

    /// #1684: a folder whose columns are wide (a wide Name, extra columns) leaves the pane room to
    /// be dragged wider all the same, and keeps the width: the columns scroll.
    #[test]
    fn wide_columns_do_not_stop_the_preview_being_dragged() {
        let mut i = input(0.);
        i.wants_preview = true;
        i.name_w = Some(theme::col_name() + crate::theme::scaled_px(900.));
        i.bar = bare() + crate::theme::scaled_px(600.);
        assert_eq!(preview_room(&i), crate::theme::scaled_px(600.));
        i.preview_user = Some(crate::theme::scaled_px(600.));
        let f = fit(&i);
        assert!(
            f.preview && f.preview_w == crate::theme::scaled_px(600.),
            "{f:?}"
        );
    }

    /// The drag range leaves the list its bare minimum while the preview stays above its
    /// minimum, and stays valid in a cramped pane.
    #[test]
    fn preview_room_leaves_the_list_its_minimum() {
        let mut i = input(0.);
        i.bar = bare() + crate::theme::scaled_px(600.);
        assert_eq!(preview_room(&i), crate::theme::scaled_px(600.));
        i.bar = crate::theme::scaled_px(300.);
        assert_eq!(preview_room(&i), preview_min());
        i.bar = crate::theme::scaled_px(4000.);
        assert_eq!(preview_room(&i), preview_drag_max());
    }

    /// A split tab's preview keeps its width while both panes keep their full columns, then
    /// narrows (to its minimum) before the panes shrink, and hides only when the panes' bare
    /// lists don't fit beside it; the panes share what it leaves by the divider.
    #[test]
    fn shared_preview_narrows_then_hides() {
        let mins = [bare(), bare()];
        let wants = [comfy(), comfy()];
        let window = crate::theme::scaled_px(1600.);
        let want = preview_width(window, None);
        let roomy = comfy() * 2. + shared_gap() + crate::theme::scaled_px(500.);
        let wide = shared_preview(window, roomy, 0.5, mins, wants, None, None).expect("fits");
        assert_eq!(wide.width, want);
        assert_eq!(wide.reserve(), want + shared_gap());
        // Both panes' columns are cramped: the preview is at its minimum, the panes still full.
        let cramped = comfy() * 2. + shared_gap() + preview_min() - px(1.);
        let f = shared_preview(window, cramped, 0.5, mins, wants, None, None).expect("fits");
        assert_eq!(f.width, preview_min());
        // Exactly two bare lists, the gap and the minimum preview.
        let tight = bare() * 2. + shared_gap() + preview_min();
        let f = shared_preview(window, tight, 0.5, mins, wants, None, None)
            .expect("fits at its minimum");
        assert_eq!(f.width, preview_min());
        assert!(shared_preview(window, tight - px(1.), 0.5, mins, wants, None, None).is_none());
        // An uneven divider: the narrower side decides.
        let uneven = comfy() * 3. + shared_gap();
        let left = shared_preview(window, uneven, 0.4, mins, wants, None, None).expect("fits");
        assert_eq!(
            left.room,
            (uneven - shared_gap() - bare() / 0.4).min(preview_drag_max())
        );
        // A dragged width is kept within what the bare lists leave, the columns scrolling.
        let content = bare() * 2. + shared_gap() + crate::theme::scaled_px(700.);
        let dragged = shared_preview(
            window,
            content,
            0.5,
            mins,
            wants,
            Some(crate::theme::scaled_px(900.)),
            None,
        )
        .expect("fits");
        assert_eq!(dragged.width, content - shared_gap() - bare() * 2.);
        assert_eq!(dragged.width, dragged.room);
        // With the room it was dragged in, the same width back in that room, and in a narrower
        // one a share of it (the panes keep their bare lists).
        let user = Some(crate::theme::scaled_px(300.));
        let big = comfy() * 2. + shared_gap() + crate::theme::scaled_px(900.);
        let back = shared_preview(window, big, 0.5, mins, wants, user, Some(big)).expect("fits");
        assert_eq!(back.width, crate::theme::scaled_px(300.));
        let small = big * 0.9;
        let less = shared_preview(window, small, 0.5, mins, wants, user, Some(big)).expect("fits");
        assert!(less.width < back.width && less.width >= preview_min());
    }

    /// #1684, as File Explorer behaves: a dragged width is kept as a share of the room it was
    /// dragged in. Walking the window narrower and back, the list and the preview shrink together,
    /// the list never goes below its minimum, the preview hides once it can't keep its own
    /// minimum, and in the room it was dragged in the width is exactly the one dragged.
    #[test]
    fn a_dragged_preview_shrinks_with_the_window_and_comes_back() {
        let dragged = crate::theme::scaled_px(500.);
        let room = bare() + crate::theme::scaled_px(700.);
        let mut i = input(0.);
        i.wants_preview = true;
        i.preview_user = Some(dragged);
        i.preview_room = Some(room);
        let mut hidden = false;
        let mut shrunk = false;
        for share in [1., 0.8, 0.6, 0.3, 0.8, 1.] {
            i.bar = room * share;
            let f = fit(&i);
            if i.bar - preview_min() < bare() {
                assert!(!f.preview, "{share}: no room for the preview");
                hidden = true;
                continue;
            }
            assert!(f.preview, "{share}");
            assert!(
                i.bar - f.preview_w >= bare() - px(0.01),
                "{share}: the list's minimum"
            );
            if share < 1. {
                assert!(f.preview_w < dragged, "{share}: smaller with the window");
                shrunk = true;
            } else {
                assert_eq!(f.preview_w, dragged, "back in the room it was dragged in");
            }
        }
        assert!(hidden && shrunk);
        // The same width, a share of the room: the list and the preview keep their proportion
        // while the list is above its minimum.
        i.bar = room * 0.9;
        let f = fit(&i);
        let expected = dragged * 0.9;
        assert!(
            f.preview && (f.preview_w - expected).abs() <= px(0.01),
            "{f:?}"
        );
    }

    /// Columns are laid out left to right: the row is its padding, Name and each other column
    /// with the gap before it, so it ends where the last column does, whatever the pane's width.
    #[test]
    fn the_row_spans_exactly_the_columns() {
        let rest = others().iter().fold(px(0.), |s, w| s + col_gap() + *w);
        for room in [
            crate::theme::scaled_px(400.),
            crate::theme::scaled_px(900.),
            crate::theme::scaled_px(2400.),
        ] {
            let c = columns(room, Some(crate::theme::scaled_px(300.)), &others());
            assert_eq!(
                c.name,
                crate::theme::scaled_px(300.),
                "the user's width wins at {room:?}"
            );
            assert_eq!(
                c.row,
                row_pad_l() + crate::theme::scaled_px(300.) + rest + row_pad_r()
            );
        }
        // Each column's right edge (where its divider is) moves with the columns before it only.
        let narrow = columns(
            crate::theme::scaled_px(900.),
            Some(crate::theme::scaled_px(300.)),
            &others(),
        );
        let wide = columns(
            crate::theme::scaled_px(900.),
            Some(crate::theme::scaled_px(360.)),
            &others(),
        );
        assert_eq!(wide.row - narrow.row, crate::theme::scaled_px(60.));
    }

    /// Until the user sizes it, Name takes what the other columns leave, between its bounds: a
    /// wide window gets a roomy name and blank space after the columns, a narrow one the minimum
    /// (and scrolls sideways). A wider or an extra column takes its room from Name.
    #[test]
    fn the_default_name_width_follows_the_room() {
        let rest =
            others().iter().fold(px(0.), |s, w| s + col_gap() + *w) + row_pad_l() + row_pad_r();
        let mid = columns(rest + crate::theme::scaled_px(380.), None, &others());
        assert_eq!(mid.name, crate::theme::scaled_px(380.));
        assert_eq!(
            mid.row,
            rest + crate::theme::scaled_px(380.),
            "fills the room exactly"
        );
        let wide = columns(crate::theme::scaled_px(2400.), None, &others());
        assert_eq!(wide.name, theme::col_name_max());
        assert!(
            wide.row < crate::theme::scaled_px(2400.),
            "blank background after the columns"
        );
        let wider = [
            theme::col_modified(),
            theme::col_type(),
            crate::theme::scaled_px(200.),
        ];
        let c = columns(rest + crate::theme::scaled_px(380.), None, &wider);
        assert_eq!(
            c.name,
            crate::theme::scaled_px(380.) - (crate::theme::scaled_px(200.) - theme::col_size())
        );
        assert_eq!(
            c.row,
            rest + crate::theme::scaled_px(380.),
            "a wider Size still fits"
        );
        let more = [
            theme::col_modified(),
            theme::col_modified(),
            theme::col_type(),
            theme::col_size(),
        ];
        let c = columns(rest + crate::theme::scaled_px(420.), None, &more);
        assert_eq!(
            c.name,
            crate::theme::scaled_px(420.) - col_gap() - theme::col_modified()
        );
        assert_eq!(
            c.row,
            rest + crate::theme::scaled_px(420.),
            "so does an extra column"
        );
        let narrow = columns(crate::theme::scaled_px(300.), None, &others());
        assert_eq!(narrow.name, theme::col_name());
        assert!(
            narrow.row > crate::theme::scaled_px(300.),
            "wider than the pane: the list scrolls"
        );
    }

    /// Narrow panes keep every column in view as long as they can: the preview pane gives way
    /// first, narrowing to its minimum; then the list shrinks (its columns scroll) until its bare
    /// minimum, where the preview hides. It comes back at full width when there's room (#1006).
    #[test]
    fn narrow_panes_keep_their_columns_and_squeeze_the_preview() {
        let with_preview = |bar: Pixels| {
            let mut i = input(0.);
            i.bar = bar;
            i.window = bar + theme::sidebar_width();
            i.wants_preview = true;
            fit(&i)
        };
        let wide = with_preview(crate::theme::scaled_px(1400.));
        assert!(
            wide.preview && wide.preview_w == preview_width(crate::theme::scaled_px(1648.), None)
        );
        let at = comfy() + preview_w_min();
        let f = with_preview(at);
        assert!(f.preview && f.preview_w == preview_w_min(), "{f:?}");
        let f = with_preview(at - crate::theme::scaled_px(10.));
        assert!(
            f.preview && f.preview_w == preview_w_min() - crate::theme::scaled_px(10.),
            "{f:?}"
        );
        let f = with_preview(comfy() + preview_min());
        assert!(f.preview && f.preview_w == preview_min(), "{f:?}");
        // Past that the list shrinks while the preview stays at its minimum.
        let f = with_preview(comfy() + preview_min() - crate::theme::scaled_px(30.));
        assert!(f.preview && f.preview_w == preview_min(), "{f:?}");
        let f = with_preview(bare() + preview_min());
        assert!(f.preview && f.preview_w == preview_min(), "{f:?}");
        let f = with_preview(bare() + preview_min() - px(1.));
        assert!(!f.preview, "{f:?}");
        assert!(!fit(&input(1400.)).preview, "only when switched on");
    }

    /// Levels above the parent get room beside it one whole column at a time, once the current
    /// column has what it wants, and never more than there are.
    #[test]
    fn levels_fit_beside_the_parent_whole() {
        let beside = |list: f32, above| levels_beside(px(list), px(240.), px(300.), above);
        assert_eq!(beside(0., 4), 0, "before the first layout");
        assert_eq!(beside(779., 4), 0);
        assert_eq!(beside(780., 4), 1);
        assert_eq!(beside(1100., 4), 2);
        assert_eq!(beside(4000., 4), 4);
        assert_eq!(beside(4000., 0), 0);
        assert_eq!(levels_beside(px(900.), px(0.), px(300.), 4), 0);
    }

    /// Column view with a sized current column: the preview takes what the two columns leave,
    /// down to its minimum (the current column gives way after that), then hides. Unsized, the
    /// preview keeps its own width as before.
    #[test]
    fn column_view_preview_takes_what_the_columns_leave() {
        let columns = |bar: f32, current: Option<f32>| {
            let mut i = input(bar);
            i.details = false;
            i.columns_view = true;
            i.wants_preview = true;
            i.parent_w = crate::theme::scaled_px(240.);
            i.current_w = current.map(px);
            i
        };
        let f = fit(&columns(1400., Some(300.)));
        assert!(
            f.preview && f.preview_w == px(1400. - 4. - 240. - 300.),
            "{f:?}"
        );
        let f = fit(&columns(1400., None));
        assert_eq!(
            f.preview_w,
            preview_width(
                crate::theme::scaled_px(1400.) + theme::sidebar_width(),
                None
            )
        );
        // No room left for the preview's minimum: it stays at that while the list keeps its own.
        let f = fit(&columns(800., Some(400.)));
        assert!(f.preview && f.preview_w == preview_min(), "{f:?}");
        assert!(!fit(&columns(500., Some(400.))).preview);
        // A narrow current column is its own minimum, so a small pane keeps the preview.
        let f = fit(&columns(4. + 240. + 160. + 300., Some(160.)));
        assert!(
            f.preview && f.preview_w == crate::theme::scaled_px(300.),
            "{f:?}"
        );
        // Dragging stops where the preview would go below its minimum.
        let i = columns(1400., Some(300.));
        assert_eq!(current_room(&i), px(1400. - 4. - 240.) - preview_min());
        // The parent may take room until the current column is down to its own width.
        assert_eq!(
            parent_room(&i),
            crate::theme::scaled_px(1400.)
                - paper_margin()
                - crate::theme::scaled_px(300.)
                - preview_min()
        );
        assert_eq!(
            parent_room(&columns(1400., None)),
            crate::theme::scaled_px(1400.) - row_chrome() - name_min() - preview_min()
        );
        assert_eq!(parent_room(&columns(300., None)), view_column_min());
    }

    fn crumbs(widths: &[f32]) -> Vec<Pixels> {
        widths.iter().map(|w| px(*w)).collect()
    }

    /// Wide enough: the whole path shows, nothing collapses.
    #[test]
    fn crumbs_show_in_full_when_they_fit() {
        let w = crumbs(&[40., 80., 80., 80., 120.]);
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(400.),
                crate::theme::scaled_px(30.)
            ),
            None
        );
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(1000.),
                crate::theme::scaled_px(30.)
            ),
            None
        );
        // A drive alone has nothing to hide.
        assert_eq!(
            collapse_crumbs(
                &crumbs(&[900.]),
                crate::theme::scaled_px(100.),
                crate::theme::scaled_px(30.)
            ),
            None
        );
    }

    /// A folder right under a drive: the drive goes when the two don't fit (D#620).
    #[test]
    fn two_crumbs_give_up_the_drive() {
        let fit = |avail| {
            collapse_crumbs(
                &crumbs(&[90., 80.]),
                crate::theme::scaled_px(avail),
                crate::theme::scaled_px(30.),
            )
        };
        assert_eq!(fit(170.), None);
        assert_eq!(fit(169.), Some(0..1));
        assert_eq!(fit(20.), Some(0..1));
    }

    /// The blank end gives way before the current folder's name is unreadable, and only then.
    #[test]
    fn the_blank_end_gives_way_to_a_short_name() {
        let fit = |widths: &[f32], avail| {
            fit_crumbs(
                &crumbs(widths),
                crate::theme::scaled_px(avail),
                crate::theme::scaled_px(46.),
                crate::theme::scaled_px(32.),
            )
        };
        // C: › Game
        assert_eq!(fit(&[29., 72.], 101.), (None, false));
        assert_eq!(fit(&[29., 72.], 76.), (None, true), "both fit in its room");
        assert_eq!(fit(&[29., 72.], 60.), (Some(0..1), true));
        // "… › Game" of a deep path fits without it.
        assert_eq!(fit(&[29., 90., 90., 72.], 120.), (Some(0..3), false));
        // A long name in a wide bar is cut short and the blank end stays.
        assert_eq!(fit(&[29., 900.], 400.), (Some(0..1), false));
    }

    /// Too narrow: levels collapse from the middle, keeping the drive and the current folder.
    #[test]
    fn crumbs_collapse_from_the_middle() {
        let w = crumbs(&[40., 80., 80., 80., 80., 120.]);
        // Hiding one middle level is enough.
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(450.),
                crate::theme::scaled_px(30.)
            ),
            Some(2..3)
        );
        // Then it grows outwards, alternating, towards the drive first.
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(370.),
                crate::theme::scaled_px(30.)
            ),
            Some(1..3)
        );
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(300.),
                crate::theme::scaled_px(30.)
            ),
            Some(1..4)
        );
        // Only the drive, "…" and the current folder fit.
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(190.),
                crate::theme::scaled_px(30.)
            ),
            Some(1..5)
        );
        // Not even that: the drive goes too, leaving "… › current folder".
        assert_eq!(
            collapse_crumbs(
                &w,
                crate::theme::scaled_px(50.),
                crate::theme::scaled_px(30.)
            ),
            Some(0..5)
        );
    }
}
