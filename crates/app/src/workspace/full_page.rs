// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the pages that fill a tab are made of: the highlights after an update
//! (`highlights_page.rs`) and the welcome page (`welcome/page.rs`). Text and choices on the left, a
//! picture on the right (under the text in a narrow page), a row at the bottom that goes from one
//! part to the next, all of it over soft lights of the part shown (`backdrop.rs`).

use std::sync::Arc;

use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, Context, Corners, Div, ElementId, Pixels, Rgba,
    ScrollHandle, Size, Stateful, Window, canvas, div, prelude::*, px, size,
};

pub(super) mod backdrop;
mod clip;
mod player;

pub(super) use player::Player;

use backdrop::Backdrops;

use crate::a11y::A11yExt as _;
use crate::components::{Button, ButtonSize, ButtonVariant};
use crate::keynav::KeyStop as _;
use crate::theme::{self, OverLights};

/// The room a picture is made for; recorded ones are drawn at one and a half times.
pub(super) const STAGE: Size<f32> = Size {
    width: 816.,
    height: 608.,
};
const STAGE_TEXELS: f32 = 1224.;
/// The left column: its width, and the room beside it.
const TEXT_W: f32 = 304.;
const TEXT_LEFT: f32 = 40.;
/// How far under the top of the picture the text starts.
const TEXT_TOP: f32 = 64.;
/// The row at the bottom.
const FOOT_H: f32 = 64.;
/// A page narrower than this has the picture under the text.
const BESIDE_MIN: f32 = 860.;

/// Where a page's parts go, kept from one frame to the next.
pub(super) struct Layout {
    pub(super) scroll: ScrollHandle,
    /// How large the page was last drawn, which decides how large the picture is; zero before the
    /// first frame.
    size: Size<Pixels>,
    narrow: bool,
}

impl Layout {
    pub(super) fn new() -> Self {
        Self {
            scroll: ScrollHandle::new(),
            size: Size::default(),
            narrow: false,
        }
    }

    /// Called first as the page is drawn. Returns whether it became narrow or wide just now.
    pub(super) fn begin(&mut self, window: &Window) -> bool {
        if self.size == Size::default() {
            // Not measured yet: about what it will be, so the picture doesn't change its size.
            let window = window.viewport_size();
            self.size = size(
                window.width - theme::sidebar_width() - theme::paper_gap(),
                window.height - theme::h_bar() - theme::paper_gap(),
            );
        }
        let narrow = self.size.width < theme::width_for_text(BESIDE_MIN);
        std::mem::replace(&mut self.narrow, narrow) != narrow
    }

    /// Whether the picture is under the text.
    pub(super) const fn narrow(&self) -> bool {
        self.narrow
    }

    /// Notes how large the page is drawn; `of` finds the page's layout. Goes in the page itself.
    pub(super) fn measure<T: 'static>(
        &self,
        of: fn(&mut T) -> &mut Self,
        cx: &Context<T>,
    ) -> impl IntoElement + use<T> {
        let drawn = self.size;
        let page = cx.entity().downgrade();
        canvas(
            move |bounds, _, cx| {
                if bounds.size != drawn {
                    cx.defer(move |cx| {
                        let _ = page.update(cx, |page, cx| {
                            of(page).size = bounds.size;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// How large the picture is drawn in the page as it is now.
    pub(super) fn stage(&self, window: &Window) -> Size<Pixels> {
        let view = self.size;
        let room = if self.narrow {
            size(view.width - theme::s_24() * 2., Pixels::MAX)
        } else {
            size(
                view.width
                    - theme::scaled_px(TEXT_LEFT)
                    - theme::width_for_text(TEXT_W)
                    - theme::s_8(),
                self.over_foot(),
            )
        };
        stage_size(room, window.scale_factor())
    }

    /// The height over the bottom row.
    fn over_foot(&self) -> Pixels {
        self.size.height - theme::scaled_px(FOOT_H)
    }

    /// Everything over the bottom row: the `words`, and the picture beside or under them, `stage`
    /// large ([`Self::stage`]).
    pub(super) fn middle(
        &self,
        id: &'static str,
        words: Div,
        (picture, stage): (AnyElement, Size<Pixels>),
    ) -> Stateful<Div> {
        crate::keynav::set_view(Some(self.scroll.clone()));
        let middle = div()
            .id(id)
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        if self.narrow {
            return middle.child(
                div()
                    .w_full()
                    .px(theme::s_24())
                    .pt(theme::s_24())
                    .pb(theme::s_16())
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(words)
                    .child(div().flex().justify_center().child(picture)),
            );
        }
        let height = self.over_foot();
        // The text starts beside the top of the picture's window, wherever that is.
        let top = (height - stage.height).max(px(0.)) / 2.
            + (stage.height * (TEXT_TOP / STAGE.height)).min(theme::scaled_px(TEXT_TOP));
        middle.child(
            div()
                .w_full()
                .min_h_full()
                .pl(theme::scaled_px(TEXT_LEFT))
                .flex()
                .child(
                    div()
                        .flex_none()
                        .w(theme::width_for_text(TEXT_W))
                        .pb(theme::s_16())
                        .flex()
                        .flex_col()
                        // Long text takes this room before it runs under the bottom row.
                        .child(
                            div()
                                .flex_grow(1.)
                                .min_h(theme::s_24().min(top))
                                .max_h(top),
                        )
                        .child(words.flex_none()),
                )
                .child(
                    div()
                        .flex_1()
                        .h(height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(picture),
                ),
        )
    }

    /// The row at the bottom, for the names of the page's parts and the ways on.
    pub(super) fn foot(&self, ink: &OverLights) -> Div {
        div()
            .relative()
            .flex_none()
            .h(theme::scaled_px(FOOT_H))
            .px(theme::scaled_px(if self.narrow { 24. } else { TEXT_LEFT }))
            .flex()
            .items_center()
            .gap(theme::s_8())
            .border_t_1()
            .border_color(ink.line)
    }
}

/// How large a picture is drawn in `room`: as in the design at least where it fits, and in a
/// larger window up to a little over its own pixels, so it stays sharp.
fn stage_size(room: Size<Pixels>, scale_factor: f32) -> Size<Pixels> {
    let most = (STAGE_TEXELS * 1.15 / scale_factor).max(STAGE.width);
    let own = STAGE_TEXELS / scale_factor;
    let fits = (room.width / px(STAGE.width))
        .min(room.height / px(STAGE.height))
        .max(0.)
        * STAGE.width;
    let width = fits.min(most);
    // Close to its own size: exactly that, pixel for pixel.
    let width = if width >= own && width < own * 1.04 {
        own
    } else {
        width
    };
    size(px(width), px(width * STAGE.height / STAGE.width))
}

/// The lights under a page: those of the part shown, which fade in over those of the one before.
pub(super) struct Lights {
    /// The fade's id.
    id: &'static str,
    drawn: Backdrops,
    shown: usize,
    from: usize,
}

impl Lights {
    pub(super) fn new(id: &'static str, shown: usize) -> Self {
        Self {
            id,
            drawn: Backdrops::default(),
            shown,
            from: shown,
        }
    }

    /// Those of part `ix` from now on.
    pub(super) const fn go(&mut self, ix: usize) {
        self.from = self.shown;
        self.shown = ix;
    }

    /// No fade any more: the theme changed, and the ones before are of the old one.
    pub(super) const fn settle(&mut self) {
        self.from = self.shown;
    }

    /// Lets go of what was drawn, with the page.
    pub(super) fn forget(&mut self, cx: &mut App) {
        for image in self.drawn.take() {
            crate::media::drop_image_later(image, cx);
        }
    }

    /// One part's lights and the grain over them.
    fn layer(&self, ix: usize, dark: bool) -> impl IntoElement + use<> {
        let lights = self.drawn.lights(ix, dark);
        let grain = self.drawn.grain();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                // The page's own rounded corners.
                let round = Corners::all(theme::r_paper());
                backdrop::paint(bounds, round, (ix, dark), lights, window);
                if let Some(grain) = grain {
                    super::grain::cover(bounds, &grain, window);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    pub(super) fn draw(&self, dark: bool) -> AnyElement {
        let under = div().absolute().inset_0();
        if theme::pure_black() {
            // Black throughout is what was asked for: the page's own.
            return under.into_any_element();
        }
        if self.from == self.shown || !crate::motion::enabled() {
            return under.child(self.layer(self.shown, dark)).into_any_element();
        }
        under
            .child(self.layer(self.from, dark))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(self.layer(self.shown, dark))
                    .with_animation(
                        (self.id, self.from * 16 + self.shown),
                        crate::motion::enter().with_easing(|t| t),
                        crate::motion::fade_in,
                    ),
            )
            .into_any_element()
    }
}

/// The name of the part shown, large.
pub(super) fn title(id: &'static str, text: String, ink: &OverLights) -> Stateful<Div> {
    div()
        .id(id)
        .a11y(gpui::Role::Heading, text.clone())
        .aria_level(1)
        .text_size(theme::fs_30())
        .font_weight(theme::FW_STRONG)
        .text_color(ink.text)
        .child(text)
}

/// The line under [`title`].
pub(super) fn lead(id: &'static str, text: String, ink: &OverLights) -> Stateful<Div> {
    let spoken = text.clone();
    div()
        .id(id)
        .a11y_text(move || spoken)
        .pt(theme::s_8())
        .pb(theme::s_20())
        .text_color(ink.soft)
        .child(text)
}

/// The frame of something to choose on the left, filled for the one chosen.
pub(super) fn choice(id: impl Into<ElementId>, on: bool, ink: &OverLights) -> Stateful<Div> {
    let (fill, line) = (ink.on, ink.line);
    div()
        .id(id)
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_start()
        .gap(theme::s_12())
        .rounded(theme::r_8())
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .map(|d| {
            if on {
                d.bg(fill).border_color(line)
            } else {
                d.hover(move |s| {
                    s.bg(Rgba {
                        a: fill.a * 0.5,
                        ..fill
                    })
                })
            }
        })
}

/// Part `ix`'s name in the row at the bottom.
pub(super) fn foot_name(
    (id, ix): (&'static str, usize),
    name: String,
    on: bool,
    ink: &OverLights,
) -> Stateful<Div> {
    let text = ink.text;
    div()
        .id((id, ix))
        .debug_selector(move || format!("{id}-{ix}"))
        .a11y(gpui::Role::Tab, name.clone())
        .aria_selected(on)
        .key_stop()
        // Long names in a small page give way, not the buttons beside them.
        .min_w_0()
        .truncate()
        .px(theme::s_12())
        .py(theme::s_6())
        .rounded(theme::r_8())
        .border_1()
        .border_color(gpui::transparent_black())
        .text_size(theme::fs_13())
        .text_color(ink.soft)
        .cursor_pointer()
        // On the one chosen too, though it changes nothing there: without it the name isn't told
        // that the pointer left, and stays lit once another is chosen.
        .hover(move |s| s.text_color(text))
        .when(on, |d| {
            d.bg(ink.on)
                .border_color(ink.line)
                .text_color(text)
                .font_weight(theme::FW_STRONG)
        })
        .child(name)
}

/// The row of [`foot_name`]s.
pub(super) fn foot_names(
    id: &'static str,
    label: String,
    names: impl IntoIterator<Item = Stateful<Div>>,
) -> Stateful<Div> {
    div()
        .id(id)
        .a11y(gpui::Role::TabList, label)
        .flex_1()
        .min_w_0()
        .flex()
        .gap(theme::s_4())
        .children(names)
}

/// A button of the bottom row beside the one that goes on.
pub(super) fn quiet(id: &'static str, label: String, ink: &OverLights) -> Button {
    Button::new(id, label)
        .variant(ButtonVariant::Quiet)
        .size(ButtonSize::Regular)
        .key_stop()
        .text_color(ink.soft)
}

/// An outlined button over the lights.
pub(super) fn outlined(id: &'static str, label: String, ink: &OverLights) -> Button {
    Button::new(id, label)
        .size(ButtonSize::Regular)
        .key_stop()
        .bg(ink.on)
        .border_color(ink.line)
        .text_color(ink.text)
}

/// Draws `image` over the whole of `bounds`.
fn paint(bounds: Bounds<Pixels>, image: Arc<gpui::RenderImage>, window: &mut Window) {
    if let Err(err) = window.paint_image(bounds, bounds, Corners::default(), image, 0, false) {
        log::debug!("a page's picture not drawn: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_fits_and_stays_sharp() {
        let width = |w: f32, h: f32, scale| f32::from(stage_size(size(px(w), px(h)), scale).width);
        // The design's window at 150%: pixel for pixel.
        assert_eq!(width(818., 608., 1.5), 816.);
        // A larger one: a little larger at 150%, and no more; at 100% up to its own pixels.
        assert!((930. ..945.).contains(&width(1500., 1200., 1.5)));
        assert!(width(1500., 1200., 1.) > 1224.);
        // A smaller one: all of it in the room there is.
        let small = stage_size(size(px(500.), px(600.)), 1.);
        assert_eq!(small.width, px(500.));
        let low = stage_size(size(px(900.), px(304.)), 1.);
        assert_eq!((low.width, low.height), (px(408.), px(304.)));
    }
}
