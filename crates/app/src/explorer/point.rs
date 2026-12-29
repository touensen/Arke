// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Single-click mode's point to select, as in File Explorer: the mouse resting on an item selects
//! it (#46). The same in a folder, in search results and in the Recycle Bin ([`PointList`]).

use std::sync::Arc;

use arke_core::Selection;
use gpui::{App, Context, Modifiers, MouseMoveEvent, Task, Window};

/// The item the mouse rests on, about to be selected: where it is drawn, what it is known by, and
/// what waits for the mouse to have rested long enough.
#[derive(Default)]
pub(crate) struct HoverPick(Option<(usize, Arc<str>, Task<()>)>);

impl HoverPick {
    /// Nothing is about to be selected: a press decided the selection, which this must not undo.
    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    fn waits_for(&self, ix: usize) -> bool {
        self.0.as_ref().is_some_and(|(at, _, _)| *at == ix)
    }
}

/// Whether resting on the item `key` changes nothing: it is the only one selected, with the cursor
/// on it (`at_cursor`), or one of several, which stay so the user can press on it and drag them
/// all (#1949).
pub(crate) fn stays_picked(selection: &Selection, key: &str, at_cursor: bool) -> bool {
    selection.contains(key) && (selection.len() > 1 || at_cursor)
}

/// A list whose items are selected by resting on them.
pub(crate) trait PointList: Sized + 'static {
    fn hover_pick(&mut self) -> &mut HoverPick;

    /// What the item at `ix` is known by, whatever row it has once the time has passed.
    fn hover_key(&self, ix: usize) -> Option<Arc<str>>;

    /// Whether the mouse only rests: not while something is renamed or a rectangle is drawn. Not
    /// while the list's menu is open, either: it acts on the selection, which has to stay what was
    /// right-clicked (#935).
    fn may_point(&self, cx: &App) -> bool;

    /// The hover time passed on the item `key`, last at `ix`: selects only it and moves the
    /// keyboard cursor there, so Shift+arrows extend from it.
    fn pick_hovered(&mut self, ix: usize, key: &str, cx: &mut Context<Self>);

    /// The pointer moved over item `ix`. Starts the hover timer unless the item already waits for
    /// it or the move is a drag, a press, a modifier chord, or a finger or pen.
    fn on_row_pointer_move(
        &mut self,
        ix: usize,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button.is_some()
            || !points(self, event.modifiers, cx)
            || crate::platform::sys::pointer_is_touch_or_pen()
        {
            // Not a resting pointer: whatever was pending is off.
            self.hover_pick().clear();
            return;
        }
        let Some(key) = self.hover_key(ix) else {
            return;
        };
        let pending = self.hover_pick().0.as_ref();
        if pending.is_some_and(|(at, waiting, _)| *at == ix && *waiting == key) {
            return;
        }
        let wait = crate::platform::sys::mouse_hover_time();
        let task = cx.spawn_in(window, {
            let key = Arc::clone(&key);
            async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.hover_pick().clear();
                    // Checked again: the buttons, keys and list can change while the timer runs.
                    if points(this, window.modifiers(), cx) {
                        this.pick_hovered(ix, &key, cx);
                    }
                });
            }
        });
        self.hover_pick().0 = Some((ix, key, task));
    }

    /// The pointer left item `ix`: its pending selection is off.
    fn on_row_pointer_left(&mut self, ix: usize) {
        if self.hover_pick().waits_for(ix) {
            self.hover_pick().clear();
        }
    }
}

/// Whether pointing selects in `list` now, with the modifier keys `held`.
fn points<L: PointList>(list: &L, held: Modifiers, cx: &App) -> bool {
    crate::prefs::point_to_select()
        && !(held.control || held.shift || held.alt || held.platform)
        && list.may_point(cx)
        && !cx.has_active_drag()
}
