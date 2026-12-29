// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Moving through a page's controls with the keyboard (#322): Tab and Shift+Tab go from control
//! to control in the order they are drawn, Space and Enter press the one with the focus, and a
//! ring shows which one it is while the keyboard is in use.
//!
//! A control joins with [`KeyStop::key_stop`]: it becomes a tab stop (GPUI keeps the order, see
//! `Window::focus_next`), and GPUI presses it on Space or Enter. The page's Tab action calls
//! [`next`] or [`prev`], which also asks for the control to be brought into view: the control
//! reports where it is when it is next drawn with the focus, and the page's scroll moves just
//! enough to show it ([`reveal`]). Clicking a control doesn't scroll anything.
//!
//! A list of rows on such a page is one Tab stop, and the arrows go along it ([`list_stop`],
//! [`list_row`]): the keyboard shortcuts, the "Open with" programs and the menu order's lists.
//!
//! Only Settings uses this; elsewhere Arke's areas keep their own keys (arrows, F6).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    App, Bounds, FocusHandle, Pixels, ScrollHandle, StatefulInteractiveElement, Styled, Window,
    point, px,
};

thread_local! {
    /// The focus moved by key: the control that has it scrolls into view when next drawn.
    static REVEAL: Cell<bool> = const { Cell::new(false) };
    /// The scrolling area of the page being drawn, set by the page each frame.
    static VIEW: RefCell<Option<ScrollHandle>> = const { RefCell::new(None) };
}

/// Room kept between a revealed control and the edge of the view.
const MARGIN: f32 = 24.;

/// Makes a control a keyboard stop of the page (see the module docs).
pub trait KeyStop: StatefulInteractiveElement + Sized {
    /// A control Tab stops at: Space and Enter press it, and a ring shows it has the keyboard.
    #[must_use]
    fn key_stop(self) -> Self {
        self.tab_index(0)
            .focus_visible(|s| s.shadow(crate::theme::focus_ring()))
            .on_focused_bounds(reveal)
    }

    /// [`Self::key_stop`] without the ring, for a control that shows the focus itself.
    #[must_use]
    fn key_stop_plain(self) -> Self {
        self.tab_index(0).on_focused_bounds(reveal)
    }
}

impl<E: StatefulInteractiveElement> KeyStop for E {}

/// The keyboard focus ring under its old name: it is a theme token now, beside the other control
/// states ([`crate::theme::focus_ring`]), and the old name keeps code written against it building.
pub use crate::theme::focus_ring as ring;

/// The page whose controls are being drawn scrolls with `scroll`; `None` once it is gone.
pub fn set_view(scroll: Option<ScrollHandle>) {
    VIEW.with_borrow_mut(|view| *view = scroll);
}

/// Moves the focus to the next control (wrapping around), and brings it into view.
pub fn next(window: &mut Window, cx: &mut App) {
    REVEAL.set(true);
    window.focus_next(cx);
    window.refresh();
}

/// Moves the focus to the previous control (wrapping around), and brings it into view.
pub fn prev(window: &mut Window, cx: &mut App) {
    REVEAL.set(true);
    window.focus_prev(cx);
    window.refresh();
}

/// Moves the focus to `handle` (a row of a list the arrow keys move along), and brings it into
/// view.
pub fn focus(handle: &FocusHandle, window: &mut Window, cx: &mut App) {
    REVEAL.set(true);
    window.focus(handle, cx);
    window.refresh();
}

/// How many rows Page Up and Page Down go in a list the arrow keys move along.
pub const PAGE_ROWS: usize = 8;

/// A list whose rows the arrow keys move along is one Tab stop (#881, #2013): the row that has the
/// keyboard (or a control of its own that has it), else the one it was last on (`last`, kept by
/// the list's owner from one frame to the next), else the first. Every list of rows in Settings
/// goes through this: each row's focus in `handles`, in the order drawn, known as `keys`.
///
/// Makes that row's focus the list's Tab stop and the others not (each handle is replaced by the
/// one to track, as GPUI reads a handle's Tab stop from the copy an element tracks), notes it in
/// `last` and gives its place; `None` for an empty list. Draw each row with its handle and
/// [`KeyStop::key_stop_plain`], and move along with [`list_step`].
pub fn list_stop<K: PartialEq + Clone>(
    keys: &[K],
    handles: &mut [FocusHandle],
    last: &mut Option<K>,
    window: &Window,
    cx: &App,
) -> Option<usize> {
    let at = handles
        .iter()
        .position(|handle| handle.contains_focused(window, cx))
        .or_else(|| {
            last.as_ref()
                .and_then(|was| keys.iter().position(|key| key == was))
        })
        .or_else(|| (!keys.is_empty()).then_some(0));
    *last = at.and_then(|at| keys.get(at).cloned());
    for (ix, handle) in handles.iter_mut().enumerate() {
        *handle = handle.clone().tab_stop(Some(ix) == at);
    }
    at
}

/// Where `key` takes the keyboard from row `at` of `count` in a list of [`list_stop`]: Up and
/// Down one row, Page Up and Page Down [`PAGE_ROWS`], Home and End to the ends, never past them.
/// `None` for any other key, or one with a modifier (which moves the row itself in a list that is
/// reordered).
pub fn list_step(key: &gpui::Keystroke, at: usize, count: usize) -> Option<usize> {
    if key.modifiers.modified() {
        return None;
    }
    let last = count.checked_sub(1)?;
    Some(match key.key.as_str() {
        "down" => (at + 1).min(last),
        "up" => at.saturating_sub(1),
        "pagedown" => (at + PAGE_ROWS).min(last),
        "pageup" => at.saturating_sub(PAGE_ROWS),
        "home" => 0,
        "end" => last,
        _ => return None,
    })
}

/// The row after `at` (`forward`) or before it in a list of `count`, round from either end to the
/// other, as in a menu. With no row yet, the first going forward and the last going back. 0 for an
/// empty list.
#[must_use]
pub fn step_around(at: Option<usize>, count: usize, forward: bool) -> usize {
    let last = count.saturating_sub(1);
    match at {
        Some(at) if forward => (at + 1).checked_rem(count).unwrap_or(0),
        Some(at) => (at + last).checked_rem(count).unwrap_or(0),
        None if forward => 0,
        None => last,
    }
}

/// How a row of a [`list_row`] list shows that it has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowFocus {
    /// The focus ring every other control of the page has: a list in Settings.
    Ring,
    /// A strong wash and no ring, as the row the arrows are on in a menu: a list drawn as a menu.
    Menu,
}

/// Row `at` of a list of [`list_stop`], whose rows' focus are `stops` (as `list_stop` left them):
/// it takes its focus, is the list's Tab stop when the list says so, and Up, Down, Page Up, Page
/// Down, Home and End take the keyboard along the list ([`list_step`]), bringing the row into
/// view. `look`: how it shows that it has the keyboard, decided here for every list.
pub fn list_row<E: KeyStop + Styled>(
    el: E,
    stops: Rc<[FocusHandle]>,
    at: usize,
    look: RowFocus,
) -> E {
    let Some(this) = stops.get(at).cloned() else {
        return el;
    };
    let el = match look {
        RowFocus::Ring => el.track_focus(&this).key_stop(),
        RowFocus::Menu => el
            .track_focus(&this)
            .key_stop_plain()
            .focus_visible(|s| s.bg(crate::theme::wash_strong())),
    };
    el.on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
        // Only the row's own keys: a control in it has its own.
        if !this.is_focused(window) {
            return;
        }
        let Some(to) = list_step(&event.keystroke, at, stops.len()) else {
            return;
        };
        if let Some(to) = stops.get(to) {
            focus(to, window, cx);
        }
        cx.stop_propagation();
    })
}

/// [`next`] kept inside `scope` (a dialog over the page): the controls outside it are passed over.
pub fn next_within(scope: &FocusHandle, window: &mut Window, cx: &mut App) {
    step_within(scope, true, window, cx);
}

/// [`prev`] kept inside `scope`.
pub fn prev_within(scope: &FocusHandle, window: &mut Window, cx: &mut App) {
    step_within(scope, false, window, cx);
}

fn step_within(scope: &FocusHandle, forward: bool, window: &mut Window, cx: &mut App) {
    let start = window.focused(cx);
    REVEAL.set(true);
    // Each step moves one stop along the window's order, so going round once is enough.
    for _ in 0..512 {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        if scope.contains_focused(window, cx) || window.focused(cx) == start {
            break;
        }
    }
    if !scope.contains_focused(window, cx) {
        window.focus(scope, cx);
    }
    window.refresh();
}

/// The control at `bounds` has the focus: scrolls the page just enough to show it, if the focus
/// was moved by key.
fn reveal(bounds: Bounds<Pixels>, window: &mut Window, _: &mut App) {
    if !REVEAL.replace(false) {
        return;
    }
    show(bounds, window);
}

/// Scrolls the page being drawn just enough to show `bounds` (also a row a Settings search went
/// to, #400). Call while the page is drawn (prepaint).
pub fn show(bounds: Bounds<Pixels>, window: &mut Window) {
    let Some(scroll) = VIEW.with_borrow(Clone::clone) else {
        return;
    };
    let view = scroll.bounds();
    let offset = scroll.offset();
    let shift = shift_to_show(bounds, view, px(MARGIN));
    if shift != px(0.) {
        // Offsets are negative going down; never past the top or the end.
        let max = scroll.max_offset().y;
        let y = (offset.y + shift).min(px(0.)).max(-max);
        scroll.set_offset(point(offset.x, y));
        // This runs while the window draws, when a refresh is ignored: the next frame shows the
        // page at its new place.
        window.on_next_frame(|window, _| window.refresh());
    }
}

/// How far to move the content (positive: down) so `item` is inside `view`, `margin` from its
/// edges where there is room; 0 when it already is. One taller than `view` has its top shown.
pub fn shift_to_show(item: Bounds<Pixels>, view: Bounds<Pixels>, margin: Pixels) -> Pixels {
    let margin = margin.min((view.size.height - item.size.height).max(px(0.)) / 2.);
    if item.top() < view.top() + margin || item.size.height > view.size.height {
        view.top() + margin - item.top()
    } else if item.bottom() > view.bottom() - margin {
        view.bottom() - margin - item.bottom()
    } else {
        px(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn at(top: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(top)), size(px(100.), px(height)))
    }

    #[test]
    fn the_arrows_go_along_a_list_and_stop_at_its_ends() {
        let key = |k: &'static str| gpui::Keystroke::parse(k).unwrap();
        assert_eq!(list_step(&key("down"), 2, 20), Some(3));
        assert_eq!(list_step(&key("up"), 2, 20), Some(1));
        assert_eq!(list_step(&key("up"), 0, 20), Some(0), "the first stays");
        assert_eq!(list_step(&key("down"), 19, 20), Some(19), "the last stays");
        assert_eq!(list_step(&key("pagedown"), 2, 20), Some(2 + PAGE_ROWS));
        assert_eq!(list_step(&key("pagedown"), 15, 20), Some(19));
        assert_eq!(list_step(&key("pageup"), 3, 20), Some(0));
        assert_eq!(list_step(&key("home"), 7, 20), Some(0));
        assert_eq!(list_step(&key("end"), 7, 20), Some(19));
        assert_eq!(
            list_step(&key("alt-down"), 2, 20),
            None,
            "a move of the row"
        );
        assert_eq!(list_step(&key("a"), 2, 20), None);
        assert_eq!(list_step(&key("down"), 0, 0), None, "nothing to go to");
    }

    #[test]
    fn a_step_goes_round_from_one_end_to_the_other() {
        assert_eq!(step_around(Some(2), 5, true), 3);
        assert_eq!(step_around(Some(2), 5, false), 1);
        assert_eq!(step_around(Some(4), 5, true), 0, "past the last");
        assert_eq!(step_around(Some(0), 5, false), 4, "before the first");
        assert_eq!(step_around(Some(0), 1, true), 0);
        assert_eq!(step_around(Some(0), 1, false), 0);
    }

    #[test]
    fn a_step_from_no_row_starts_at_an_end() {
        assert_eq!(step_around(None, 5, true), 0);
        assert_eq!(step_around(None, 5, false), 4);
        assert_eq!(step_around(None, 0, false), 0, "an empty list");
        assert_eq!(step_around(Some(0), 0, true), 0);
    }

    #[test]
    fn a_control_in_view_doesnt_move() {
        assert_eq!(shift_to_show(at(100., 40.), at(0., 500.), px(24.)), px(0.));
    }

    #[test]
    fn a_control_below_comes_up_to_the_margin() {
        assert_eq!(
            shift_to_show(at(600., 40.), at(0., 500.), px(24.)),
            px(-164.)
        );
    }

    #[test]
    fn a_control_above_comes_down_to_the_margin() {
        assert_eq!(shift_to_show(at(-50., 40.), at(0., 500.), px(24.)), px(74.));
    }

    #[test]
    fn a_control_taller_than_the_view_keeps_its_top_in_view() {
        assert_eq!(
            shift_to_show(at(-100., 800.), at(0., 500.), px(24.)),
            px(100.)
        );
        assert_eq!(
            shift_to_show(at(300., 800.), at(0., 500.), px(24.)),
            px(-300.),
            "not its end"
        );
    }
}
