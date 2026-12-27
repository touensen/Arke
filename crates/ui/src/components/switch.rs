// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The on/off switch of settings rows and option flyouts.

use std::cell::RefCell;

use gpui::{
    AnimationExt as _, AnyElement, App, Div, ElementId, Rgba, Role, SharedString, Stateful,
    StyleRefinement, Window, div, prelude::*,
};

use super::ToggleHandler;
use crate::a11y::{self, A11yExt as _};
use crate::keynav::KeyStop;
use crate::{motion, theme};

thread_local! {
    /// The switch that was just clicked (and a serial per click). Only it animates; the rest draw
    /// in place, so a page drawn again doesn't replay every switch.
    static LAST_TOGGLE: RefCell<Option<(ElementId, usize)>> = const { RefCell::new(None) };
}

/// The track's inner width (40 less the border and padding) less the thumb: how far the thumb
/// moves, at 100%.
const TRAVEL: f32 = 18.;

/// A switch: an accent track with the thumb on the right while on. The one just clicked slides
/// its thumb and fades its color. Pressed, an accent track deepens and an off thumb darkens; one
/// that can't be used turns gray (see [`track_color`]).
///
/// Screen readers read it as a switch with its state. Settings rows name it themselves: by
/// default its name is the row's title, from [`crate::a11y::label_scope`]; elsewhere give it one
/// with [`Self::label`].
#[derive(IntoElement)]
#[must_use]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent parts of its state and behavior, each set by its own builder"
)]
pub struct Switch {
    id: ElementId,
    on: bool,
    label: Option<SharedString>,
    disabled: bool,
    key_stop: bool,
    claim: bool,
    on_toggle: Option<ToggleHandler>,
    refine: StyleRefinement,
}

impl Switch {
    /// A switch, now `on` or off. `id` is also the debug selector tests find it by.
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self {
            id: id.into(),
            on,
            label: None,
            disabled: false,
            key_stop: false,
            claim: false,
            on_toggle: None,
            refine: StyleRefinement::default(),
        }
    }

    /// Its name for screen readers, where no settings row names it.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Grey and inert: no click, not a Tab stop, and read as unavailable (content search where
    /// it can't be used).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A stop of the page's Tab order ([`crate::keynav`]): Space and Enter flip it. Settings rows
    /// use this; a flyout over the folder doesn't, so the keys stay with the folder.
    pub fn key_stop(mut self) -> Self {
        self.key_stop = true;
        self
    }

    /// Read as focused: the flyout it sits in has the keyboard on it.
    pub fn claim(mut self, claim: bool) -> Self {
        self.claim = claim;
        self
    }

    /// What a click (or Space and Enter on a [`Self::key_stop`]) runs, with the state asked for.
    pub fn on_toggle(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Box::new(handler));
        self
    }

    /// Forgets the switch that was just clicked, so none animates when a page is drawn anew (a
    /// settings category opened). Another page's switch could have the same id.
    pub fn settle() {
        LAST_TOGGLE.set(None);
    }

    /// Just the drawing, for a row that takes the click and tells screen readers about the switch
    /// itself (the search panel's content search). `usable` false greys it.
    pub fn look(on: bool, usable: bool) -> Div {
        track(on, usable).bg(track_color(on, usable)).child(
            thumb()
                .ml(travel(if on { 1. } else { 0. }))
                .bg(thumb_color(on, usable)),
        )
    }
}

/// The track, without its fill.
fn track(on: bool, enabled: bool) -> Div {
    div()
        .flex_none()
        .w(theme::scaled_px(40.))
        .h(theme::scaled_px(20.))
        .flex()
        .items_center()
        .px(theme::scaled_px(3.))
        .rounded(theme::R_FULL)
        .border_1()
        .border_color(match (on, enabled) {
            (true, _) => theme::clear(),
            (false, true) => theme::line_strong(),
            (false, false) => theme::line(),
        })
}

/// The thumb, without its place and fill.
fn thumb() -> Div {
    div().size(theme::scaled_px(14.)).rounded(theme::R_FULL)
}

/// How far the thumb is from the left, `at` 0 (off) to 1 (on).
fn travel(at: f32) -> gpui::Pixels {
    theme::scaled_px(TRAVEL * at)
}

/// The track's fill. One that can't be used is gray, not a faded accent: under Mica a faded
/// track lets the desktop show through.
fn track_color(on: bool, enabled: bool) -> Rgba {
    match (on, enabled) {
        (true, true) => theme::signal(),
        (false, true) => theme::wash_strong(),
        (true, false) => theme::fill_disabled(),
        (false, false) => theme::wash(),
    }
}

fn thumb_color(on: bool, enabled: bool) -> Rgba {
    match (on, enabled) {
        (true, true) => theme::on_signal(),
        (false, true) => theme::text_muted(),
        (true, false) => theme::text_on_disabled(),
        (false, false) => theme::text_disabled(),
    }
}

/// `thumb` with an id, so it can darken while the switch (the `group`) is pressed.
fn pressable(thumb: Div, group: Option<SharedString>) -> Stateful<Div> {
    thumb.id("thumb").when_some(group, |d, group| {
        d.group_active(group, |s| s.bg(theme::text()))
    })
}

impl Styled for Switch {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Switch {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            id,
            on,
            label,
            disabled,
            key_stop,
            claim,
            on_toggle,
            refine,
        } = self;
        let enabled = !disabled;
        let playing = LAST_TOGGLE.with_borrow(|last| {
            last.as_ref()
                .filter(|(last, _)| *last == id && motion::enabled())
                .map(|(_, serial)| *serial)
        });
        // Animation progress 0 to 1: on moves right (0 to 1), off moves left (1 to 0).
        let place = move |t: f32| if on { t } else { 1. - t };
        // Pressed, an off switch darkens its thumb (an on one deepens its track, below).
        let press = (enabled && !on).then(|| SharedString::from(format!("switch-{id}")));
        let thumb: AnyElement = match playing {
            Some(serial) => pressable(thumb(), press.clone())
                .with_animation(("switch-thumb", serial), motion::fast(), move |el, t| {
                    let at = place(t);
                    el.ml(travel(at)).bg(theme::blend(
                        thumb_color(false, enabled),
                        thumb_color(true, enabled),
                        at,
                    ))
                })
                .into_any_element(),
            None => pressable(thumb(), press.clone())
                .ml(travel(if on { 1. } else { 0. }))
                .bg(thumb_color(on, enabled))
                .into_any_element(),
        };
        let selector = id.to_string();
        let clicked = id.clone();
        let el = track(on, enabled)
            .id(id)
            .debug_selector(move || selector)
            .role(Role::Switch)
            .aria_toggled(a11y::toggled(on));
        // One node edit per element (see `a11y`): the row's name and the disabled state in one.
        let el = match label {
            Some(label) => el.a11y(Role::Switch, label).a11y_disabled(disabled),
            None => el.a11y_node(move |node| {
                a11y::name_from_scope(node);
                if disabled {
                    node.set_disabled();
                }
            }),
        };
        let mut el = el
            .when(key_stop && enabled, KeyStop::key_stop)
            .when(claim, StatefulInteractiveElement::aria_active_descendant)
            .child(thumb)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .when_some(press, InteractiveElement::group)
                    // Only pressed: under the pointer the track keeps its color, so the fade of
                    // the switch just clicked (the pointer is still on it) shows.
                    .when(on, |d| d.active(|s| s.bg(theme::accent_pressed())))
                    .when_some(on_toggle, |d, handler| {
                    d.on_click(move |_, window, cx| {
                        let serial = LAST_TOGGLE
                            .with_borrow(|last| last.as_ref().map_or(0, |(_, serial)| serial + 1));
                        LAST_TOGGLE.set(Some((clicked.clone(), serial)));
                        handler(!on, window, cx);
                    })
                })
            });
        el.style().refine(&refine);
        match playing {
            Some(serial) => el
                .with_animation(("switch-track", serial), motion::fast(), move |el, t| {
                    el.bg(theme::blend(
                        track_color(false, enabled),
                        track_color(true, enabled),
                        place(t),
                    ))
                })
                .into_any_element(),
            None => el.bg(track_color(on, enabled)).into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{aria, click, open, tab_and_press};

    /// A settings row's switch, named by the row, that turns `on` to what it is asked for.
    fn row(on: &Rc<Cell<bool>>, disabled: bool) -> impl Fn() -> gpui::AnyElement + 'static {
        let on = Rc::clone(on);
        move || {
            let set = Rc::clone(&on);
            div()
                .child(crate::a11y::label_scope("Show hidden files".into()))
                .child(
                    Switch::new("hidden", on.get())
                        .disabled(disabled)
                        .key_stop()
                        .on_toggle(move |want, _, _| set.set(want)),
                )
                .child(crate::a11y::end_label_scope())
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_flips_it(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, row(&on, false));
        click(cx, "hidden");
        assert!(on.get());
        click(cx, "hidden");
        assert!(!on.get());
    }

    #[gpui::test]
    fn space_flips_a_key_stop(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(false));
        let cx = open(cx, row(&on, false));
        tab_and_press(cx, "space");
        assert!(on.get());
    }

    #[gpui::test]
    fn a_disabled_switch_stays_as_it_is(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(true));
        let cx = open(cx, row(&on, true));
        click(cx, "hidden");
        tab_and_press(cx, "space");
        assert!(on.get());
    }

    #[gpui::test]
    fn screen_readers_read_the_row_title_and_the_state(cx: &mut TestAppContext) {
        let on = Rc::new(Cell::new(true));
        let cx = open(cx, row(&on, false));
        let aria = aria(cx, "Show hidden files");
        assert!(aria.contains("\"role\": \"Switch\""), "{aria}");
        assert!(aria.contains("\"toggled\": \"True\""), "{aria}");
    }
}
