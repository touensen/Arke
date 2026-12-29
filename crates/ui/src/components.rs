// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Reusable controls drawn the way Arke draws them everywhere: buttons, icon buttons, links,
//! toggles, switches, checkboxes, cards, menu rows, a dropdown's list, dialogs and their buttons,
//! the segmented control, keycaps, the frames of text boxes and the layer a click outside lands on.
//!
//! Each one is built from explicit inputs (its text, icon, state and handlers) and reads nothing
//! of the app: what it says comes from the caller, in the user's language, and what a click does
//! is the caller's handler. They take their sizes and colors from [`crate::theme`] only, so a
//! control looks the same on every page.
//!
//! They are GPUI [`RenderOnce`](gpui::RenderOnce) components: a builder, dropped into a parent
//! with `.child(...)`. Most implement [`Styled`](gpui::Styled), so a caller can still place one
//! (`.flex_none()`, `.w_full()`); those also have `into_div()`, the control as the `div` it draws,
//! for behavior that lives in the app (a tooltip below a toolbar button, a toolbar's own key
//! handling). The text box frames ([`field_frame`], [`search_frame`]) and a segment's style
//! ([`segment`]) are functions on the caller's own element, as what goes in them differs from
//! place to place.

pub mod button;
pub mod card;
pub mod checkbox;
pub mod click_away;
pub mod dialog;
pub mod dialog_buttons;
pub mod dropdown;
pub mod field;
pub mod hue_strip;
pub mod icon_button;
pub mod keycap;
pub mod link;
pub mod menu_row;
pub mod segmented;
pub mod swatch;
pub mod switch;
pub mod toggle;

pub use button::{Button, ButtonSize, ButtonVariant, uac_shield};
pub use card::Card;
pub use checkbox::{CheckState, Checkbox, check_box};
pub use click_away::click_away;
pub use dialog::{Dialog, DialogWidth, SnapToDefault, error_line, set_snap_to_default};
pub use dialog_buttons::DialogButtons;
pub use dropdown::{Dropdown, DropdownOption, dropdown_button, dropdown_divider};
pub use field::{field, field_frame, search_field, search_frame};
pub use hue_strip::hue_strip;
pub use icon_button::{IconButton, IconButtonSize};
pub use keycap::Keycap;
pub use link::Link;
pub use menu_row::MenuRow;
pub use segmented::{Segmented, segment, segment_radius};
pub use swatch::{SWATCH_RING, hues, swatch_dot, swatch_ring};
pub use switch::Switch;
pub use toggle::Toggle;

use gpui::{AnyView, App, ClickEvent, Window};

/// What a control runs when it is clicked or pressed from the keyboard.
pub(crate) type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// What a control runs when it is turned on or off: the state asked for.
pub(crate) type ToggleHandler = Box<dyn Fn(bool, &mut Window, &mut App) + 'static>;

/// Builds a control's tooltip (the app's tooltip view: arke-ui has none of its own).
pub(crate) type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>;

/// A window that draws one control, for the components' tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{
        AnyElement, Context, IntoElement, KeyUpEvent, Keystroke, Modifiers, ParentElement as _,
        PlatformInput, Render, Styled as _, TestAppContext, VisualTestContext, Window, div,
    };

    /// Draws what `build` makes, every frame, as the app's root view does: accessibility synced
    /// first.
    struct Host(Box<dyn Fn() -> AnyElement>);

    impl Render for Host {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::a11y::sync(window);
            div().size_full().child((self.0)())
        }
    }

    /// Opens a window drawing `build`'s element.
    pub(crate) fn open(
        cx: &mut TestAppContext,
        build: impl Fn() -> AnyElement + 'static,
    ) -> &mut VisualTestContext {
        let (_, cx) = cx.add_window_view(|_, _| Host(Box::new(build)));
        redraw(cx);
        cx
    }

    /// Draws the window again, until nothing more changes.
    pub(crate) fn redraw(cx: &mut VisualTestContext) {
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    }

    /// Clicks the middle of the element drawn with the debug selector `selector`.
    pub(crate) fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        redraw(cx);
    }

    /// Tab to the next control, then press and release `key` on it: GPUI presses the focused
    /// control on the release of Space or Enter.
    pub(crate) fn tab_and_press(cx: &mut VisualTestContext, key: &'static str) {
        cx.update(crate::keynav::next);
        redraw(cx);
        cx.simulate_keystrokes(key);
        let keystroke = Keystroke::parse(key).unwrap();
        cx.update(|window, cx| {
            window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
        });
        redraw(cx);
    }

    /// What a screen reader is told about the control named `label`: its `"aria"` part of the
    /// window's accessibility tree, as GPUI prints it.
    pub(crate) fn aria(cx: &mut VisualTestContext, label: &str) -> String {
        cx.simulate_a11y_activation();
        redraw(cx);
        let json = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("the tree is built once a screen reader is connected");
        let at = json
            .find(&format!("\"label\": \"{label}\""))
            .unwrap_or_else(|| panic!("no control named {label:?} in {json}"));
        let start = json[..at].rfind("\"aria\": {").unwrap();
        let end = at + json[at..].find('}').unwrap();
        json[start..end].to_owned()
    }

    /// Counts the times a handler ran.
    #[derive(Clone, Default)]
    pub(crate) struct Count(Rc<Cell<usize>>);

    impl Count {
        pub(crate) fn hit(&self) {
            self.0.set(self.0.get() + 1);
        }

        pub(crate) fn get(&self) -> usize {
            self.0.get()
        }
    }
}
