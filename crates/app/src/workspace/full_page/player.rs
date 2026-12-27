// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a page's pictures and clips are shown: the one before stays until the next has something
//! to show, which fades in over it. Nothing plays in a window nobody is at, or while another tab is
//! shown.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnimationExt as _, Context, Entity, Pixels, RenderImage, Size, Subscription, Window, canvas,
    div, prelude::*,
};

use super::clip::Clip;

/// How long one picture takes to give way to the next one.
const FADE: Duration = Duration::from_millis(180);

pub(in crate::workspace) struct Player {
    /// Its debug selector.
    id: &'static str,
    clip: Entity<Clip>,
    /// The one before `clip`, until that has something to show.
    before: Option<Entity<Clip>>,
    /// Counts what was shown, so each one fades in.
    turn: usize,
    size: Size<Pixels>,
    _active: Subscription,
}

impl Player {
    /// Plays `bytes`, a WebP.
    pub(in crate::workspace) fn new(
        id: &'static str,
        bytes: Cow<'static, [u8]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let clip = Self::clip_of(bytes, cx);
        let active = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.clip.update(cx, Clip::play);
            } else {
                this.rest(cx);
            }
        });
        Self {
            id,
            clip,
            before: None,
            turn: 0,
            size: Size::default(),
            _active: active,
        }
    }

    fn clip_of(bytes: Cow<'static, [u8]>, cx: &mut Context<Self>) -> Entity<Clip> {
        let clip = cx.new(|cx| {
            let mut clip = Clip::new(bytes, cx);
            clip.play(cx);
            clip
        });
        cx.observe(&clip, |_, _, cx| cx.notify()).detach();
        clip
    }

    /// Plays `bytes` instead; what is shown stays until they are there.
    pub(in crate::workspace) fn show(&mut self, bytes: Cow<'static, [u8]>, cx: &mut Context<Self>) {
        self.turn += 1;
        let clip = Self::clip_of(bytes, cx);
        let old = std::mem::replace(&mut self.clip, clip);
        old.update(cx, |clip, _| clip.pause());
        // One that never got to show anything has nothing to leave behind.
        if old.read(cx).shown().is_some() {
            self.before = Some(old);
        }
        cx.notify();
    }

    /// Stops on the frame shown; it goes on when it is drawn again.
    pub(in crate::workspace) fn rest(&self, cx: &mut Context<Self>) {
        self.clip.update(cx, |clip, _| clip.pause());
    }

    /// How large it is drawn, set by its page as that is drawn.
    pub(in crate::workspace) const fn set_size(&mut self, size: Size<Pixels>) {
        self.size = size;
    }
}

impl gpui::Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if window.is_window_active() {
            // Shown again after another tab.
            self.clip.update(cx, Clip::play);
        }
        let shown = self.clip.read(cx).shown().cloned();
        if shown.is_some() && self.before.is_some() {
            // The new one fades in over it; then it goes.
            let turn = self.turn;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FADE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.turn == turn && this.before.take().is_some() {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let before = self
            .before
            .as_ref()
            .and_then(|clip| clip.read(cx).shown().cloned());
        let fades = before.is_some();
        let picture = |image: Arc<RenderImage>| {
            div().absolute().inset_0().child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| super::paint(bounds, image, window),
                )
                .size_full(),
            )
        };
        let id = self.id;
        div()
            .debug_selector(move || id.to_owned())
            .relative()
            .flex_none()
            .w(self.size.width)
            .h(self.size.height)
            .children(before.map(|image| {
                let el = picture(image);
                if shown.is_none() {
                    return el.into_any_element();
                }
                el.with_animation(
                    ("player-leaves", self.turn),
                    gpui::Animation::new(FADE),
                    |el, t| el.opacity(1. - t),
                )
                .into_any_element()
            }))
            .children(shown.map(|image| {
                let el = picture(image);
                if !fades && self.turn > 0 {
                    return el.into_any_element();
                }
                el.with_animation(
                    ("player-enters", self.turn),
                    gpui::Animation::new(FADE),
                    crate::motion::fade_in,
                )
                .into_any_element()
            }))
    }
}
