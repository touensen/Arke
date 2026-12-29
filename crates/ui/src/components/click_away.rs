// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The invisible layer under a flyout, a list or a menu drawn in a window of its own.

use std::rc::Rc;

use gpui::{
    App, Deferred, ElementId, MouseButton, MouseDownEvent, Pixels, Size, Window, anchored,
    deferred, div, point, prelude::*, px,
};

/// Covers the window (`viewport`) so that a press outside what is open, with either button, only
/// runs `close`. The caller says which layer it is drawn in (`with_priority`).
pub fn click_away(
    id: impl Into<ElementId>,
    viewport: Size<Pixels>,
    close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Deferred {
    let close = Rc::new(close);
    let by_right = Rc::clone(&close);
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .id(id)
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    cx.stop_propagation();
                    close(event, window, cx);
                })
                .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    cx.stop_propagation();
                    by_right(event, window, cx);
                }),
        ),
    )
}
