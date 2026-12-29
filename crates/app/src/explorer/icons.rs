// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Icon size of the Icons view: any size from Explorer's small icons to 256 px, past its extra
//! large, picked with the slider in the view options flyout (`explorer/viewopts.rs`).
//!
//! - Ctrl+Shift+1/2/3/4 jump to extra large, large, medium and small icons (Explorer's keys).
//! - Ctrl+mouse wheel and the touchpad pinch walk one order, [`ZoomTarget::order`]: Details, List,
//!   then [`IconSize::LADDER`] (Explorer's order, minus the views Arke doesn't have).
//! - The size is remembered per folder together with the view (`folder_views.rs`). The four named
//!   sizes are stored by name, as before sizes became continuous, so older builds still read them.
//! - Thumbnails are decoded at a size matching the tile and the display scale
//!   ([`arke_core::thumbs::source_size`]), so they stay sharp on high DPI without decoding more
//!   pixels than shown.

use std::borrow::Cow;

use gpui::{
    AnyElement, Context, DispatchPhase, HitboxBehavior, PinchEvent, Pixels, ScrollDelta,
    ScrollEvent, TouchPhase, Window, canvas, prelude::*, px,
};

use super::{Explorer, ViewIcons, ViewIconsExtraLarge, ViewIconsMedium, ViewIconsSmall, ViewMode};
use crate::settings::Density;
use crate::theme;

/// Icon size of the Icons view: the edge of a tile's image area in logical pixels, a multiple of
/// [`IconSize::GRAIN`] from [`IconSize::SMALL`] to [`IconSize::LARGEST`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct IconSize(u16);

/// Pixels of precise (touchpad) scrolling that count as one wheel notch.
pub(crate) const PIXELS_PER_STEP: f32 = 48.;

/// Scale change of a touchpad pinch (the sum of its `PinchEvent::delta`s, 0.2 is 20 %) that
/// counts as one wheel notch: doubling the spread of the fingers is about three steps.
pub(crate) const PINCH_PER_STEP: f32 = 0.2;

/// How many wheel notches a scroll event is worth when zooming. A pointer wheel's `Lines` are
/// the wheel's notches times the system's "lines per notch" (three by default, more when the user
/// raised it), so counting lines as notches stepped three stops and Details jumped past List
/// (#2292). Dividing by `lines_per_notch` gives back the notches, so a fast spin that Windows
/// coalesced into two or three notches in one event is still two or three steps, and a wheel
/// that sends fractions adds up. A touchpad's pixels are counted by [`PIXELS_PER_STEP`].
pub(crate) fn wheel_notches(delta: ScrollDelta, lines_per_notch: f32) -> f32 {
    match delta {
        ScrollDelta::Lines(p) => p.y / lines_per_notch.max(1.),
        ScrollDelta::Pixels(p) => f32::from(p.y) / PIXELS_PER_STEP,
    }
}

/// The system's lines per wheel notch. Tests send one line per notch.
pub(crate) fn lines_per_notch() -> f32 {
    if cfg!(test) {
        1.
    } else {
        crate::platform::sys::wheel_lines_per_notch()
    }
}

/// Adds `notches` to what `carry` holds over and takes the whole steps out of it (positive:
/// larger), clamped to what [`zoom`] walks. The one carry every zoom input (Ctrl+wheel, pinch, in
/// folders and in the Recycle Bin) goes through.
pub(crate) fn take_steps(carry: &mut f32, notches: f32) -> i32 {
    *carry += notches;
    let whole = carry.trunc();
    *carry -= whole;
    // A wheel never sends anywhere near i32's range.
    whole.clamp(-16., 16.) as i32
}

/// What one Ctrl+wheel step lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZoomTarget {
    Icons(IconSize),
    Details,
    List,
    /// The photo wall at this size: it stays the wall.
    Photos(IconSize),
}

impl ZoomTarget {
    /// Where the stop sits in the zoom order (smallest first); icon sizes compare by pixels, so a
    /// slider size between two ladder stops still has a place in it.
    fn rank(self) -> (u8, u16) {
        match self {
            Self::Details => (0, 0),
            Self::List => (1, 0),
            Self::Icons(size) | Self::Photos(size) => (2, size.0),
        }
    }

    /// Every stop of the zoom order, smallest first: Details, the List view (when the page has
    /// it), then the icon ladder. The one list that Ctrl+wheel and the touchpad pinch both walk,
    /// so the views come in the same order as File Explorer's zoom.
    fn order(list: bool) -> impl DoubleEndedIterator<Item = Self> {
        [Self::Details]
            .into_iter()
            .chain(list.then_some(Self::List))
            .chain(IconSize::LADDER.into_iter().map(Self::Icons))
    }

    /// The stop one notch from `self`, larger or smaller; `self` at the end of the order.
    fn step(self, larger: bool, list: bool) -> Self {
        let rank = self.rank();
        let next = if larger {
            Self::order(list).find(|t| t.rank() > rank)
        } else {
            Self::order(list).rev().find(|t| t.rank() < rank)
        };
        next.unwrap_or(self)
    }
}

/// The four sizes Explorer names and the largest, smallest first, with their tile metrics.
const ANCHORS: [(IconSize, theme::Tile); 5] = [
    (IconSize::SMALL, theme::TILE_SMALL),
    (IconSize::MEDIUM, theme::TILE_MEDIUM),
    (IconSize::LARGE, theme::TILE_LARGE),
    (IconSize::EXTRA_LARGE, theme::TILE_XL),
    (IconSize::LARGEST, theme::TILE_LARGEST),
];

/// The Icons view's size and its zoom: the icon size, whether the cursor goes back into view
/// once the grid's new column count is known, and Ctrl+wheel movement not yet worth a step.
#[derive(Default)]
pub(crate) struct IconZoom {
    /// Icon size of the Icons view, remembered per folder with the view.
    pub(crate) size: IconSize,
    /// The grid's column count is about to change (new icon size or view): scroll the cursor
    /// back into view once the new count is known.
    pub(super) recenter: bool,
    /// Ctrl+wheel movement not yet worth a whole step (touchpads send small amounts).
    wheel: f32,
}

impl IconZoom {
    /// The Icons view at `size`, which a tab with no view of its own starts at (the default in
    /// Settings).
    pub(super) fn at(size: IconSize) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }
}

impl Default for IconSize {
    /// The size the Icons view always had; what new folders get.
    fn default() -> Self {
        Self::LARGE
    }
}

impl IconSize {
    /// Explorer's small icons (Ctrl+Shift+4), the smallest size.
    pub(crate) const SMALL: Self = Self(48);
    /// Medium icons (Ctrl+Shift+3).
    pub(crate) const MEDIUM: Self = Self(64);
    /// Large icons (Ctrl+Shift+2), the default.
    pub(crate) const LARGE: Self = Self(88);
    /// Extra large icons (Ctrl+Shift+1).
    pub(crate) const EXTRA_LARGE: Self = Self(192);
    /// The largest size, past extra large by the slider or Ctrl+wheel (#267): File Explorer's
    /// largest thumbnails.
    pub(crate) const LARGEST: Self = Self(256);
    /// The slider moves in steps of this many pixels.
    const GRAIN: u16 = 4;
    /// Ctrl+wheel stops, smallest to largest: roughly even ratios, through the four named sizes.
    pub(crate) const LADDER: [Self; 12] = [
        Self(48),
        Self(56),
        Self(64),
        Self(76),
        Self(88),
        Self(104),
        Self(124),
        Self(144),
        Self(168),
        Self(192),
        Self(224),
        Self(256),
    ];

    /// The size nearest to `px` image pixels, clamped to the range and snapped to the grain.
    pub(crate) fn from_px(px: f32) -> Self {
        let (lo, hi) = (f32::from(Self::SMALL.0), f32::from(Self::LARGEST.0));
        let grain = f32::from(Self::GRAIN);
        let px = if px.is_finite() { px } else { hi };
        let snapped = (px.clamp(lo, hi) / grain).round() * grain;
        // Clamped to 48..=256 above, so the cast is exact.
        Self(snapped as u16)
    }

    /// Where the size sits on the slider, 0 (small) to 1 (extra large).
    pub(crate) fn fraction(self) -> f32 {
        let (lo, hi) = (f32::from(Self::SMALL.0), f32::from(Self::LARGEST.0));
        ((f32::from(self.0) - lo) / (hi - lo)).clamp(0., 1.)
    }

    /// The size at slider position `fraction`.
    pub(crate) fn from_fraction(fraction: f32) -> Self {
        let (lo, hi) = (f32::from(Self::SMALL.0), f32::from(Self::LARGEST.0));
        Self::from_px(lo + fraction.clamp(0., 1.) * (hi - lo))
    }

    /// Tile metrics: the named sizes use their own, sizes between them are interpolated, so the
    /// grid grows smoothly while the slider moves.
    pub(crate) fn tile(self) -> theme::Tile {
        let ((a, ta), (b, tb)) = ANCHORS
            .windows(2)
            .map(|w| (w[0], w[1]))
            .find(|(_, (b, _))| self.0 <= b.0)
            .unwrap_or((ANCHORS[3], ANCHORS[4]));
        let t = (f32::from(self.0.saturating_sub(a.0)) / f32::from(b.0 - a.0)).clamp(0., 1.);
        let mix = |p: Pixels, q: Pixels| px(f32::from(p).mul_add(1. - t, f32::from(q) * t).round());
        // The tile constants are at 100%; the interface scale multiplies the result.
        let k = theme::scale_pct() as f32 / 100.;
        theme::Tile {
            w: mix(ta.w, tb.w) * k,
            // Two lines of the name; the pictures keep their size.
            h: theme::height_for_text(f32::from(mix(ta.h, tb.h)), 2., 12.),
            image: px(f32::from(self.0)) * k,
            icon: mix(ta.icon, tb.icon) * k,
        }
    }

    /// [`Self::tile`] at `density`. Compact density draws the rows of tiles closer together, like
    /// File Explorer's compact view (#438): the tile loses the room left under its two name lines
    /// (they still fit).
    pub(crate) fn tile_in(self, density: Density) -> theme::Tile {
        let tile = self.tile();
        if density == Density::Compact {
            theme::Tile {
                h: tile.h - theme::s_4(),
                ..tile
            }
        } else {
            tile
        }
    }

    /// Explorer's name for this size, when it is one of the four.
    const fn named(self) -> Option<Named> {
        match self.0 {
            48 => Some(Named::Small),
            64 => Some(Named::Medium),
            88 => Some(Named::Large),
            192 => Some(Named::ExtraLarge),
            _ => None,
        }
    }

    /// Short label: Explorer's name for the size, or its pixel size in between.
    pub(crate) fn label(self) -> Cow<'static, str> {
        match self.named() {
            Some(Named::Small) => t!("menu.view_icons_small"),
            Some(Named::Medium) => t!("menu.view_icons_medium"),
            Some(Named::Large) => t!("menu.view_icons"),
            Some(Named::ExtraLarge) => t!("menu.view_icons_xl"),
            None => t!("view.icon_px", px = self.0),
        }
    }

    /// Tooltip of the view switcher's Icons button, with the shortcut of a named size.
    pub(crate) fn tooltip(self, cx: &gpui::App) -> String {
        let (label, id) = match self.named() {
            Some(Named::Small) => (t!("ctx.view_icons_small"), "view_icons_small"),
            Some(Named::Medium) => (t!("ctx.view_icons_medium"), "view_icons_medium"),
            Some(Named::Large) => (t!("ctx.view_icons"), "view_icons"),
            Some(Named::ExtraLarge) => (t!("ctx.view_icons_xl"), "view_icons_extra_large"),
            None => return t!("ctx.view_icons_custom", px = self.0).into_owned(),
        };
        crate::commands::with_key(label, id, cx)
    }

    /// The width the photo wall's columns are asked at for this size (#289): twice the icon's,
    /// so large icons (the default) make columns of about 176 px, small ones a dense overview and
    /// the largest 512 px columns. The wall's columns then fill the list's width.
    pub(crate) fn photo_column(self) -> Pixels {
        theme::scaled_px(f32::from(self.0) * 2.)
    }

    /// The photo wall's picture size as the view options show it: its columns' width.
    pub(crate) fn photo_label(self) -> Cow<'static, str> {
        t!("view.icon_px", px = u32::from(self.0) * 2)
    }

    /// One wheel notch up (or Right on the view options slider): the next ladder stop above.
    pub(super) fn larger(self) -> Option<Self> {
        Self::LADDER.into_iter().find(|s| *s > self)
    }

    /// One wheel notch down (or Left on the slider): the next ladder stop below.
    pub(super) fn smaller(self) -> Option<Self> {
        Self::LADDER.into_iter().rev().find(|s| *s < self)
    }
}

/// The four sizes Explorer names, stored by these names as before sizes became continuous.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Named {
    Small,
    Medium,
    Large,
    ExtraLarge,
}

/// How a size is stored: a named size by name (older builds read it), any other in whole pixels
/// (older builds fall back to large icons).
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Stored {
    Named(Named),
    Pixels(f32),
}

impl serde::Serialize for IconSize {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.named() {
            Some(named) => named.serialize(s),
            None => s.serialize_u16(self.0),
        }
    }
}

impl<'de> serde::Deserialize<'de> for IconSize {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Stored::deserialize(d)? {
            Stored::Named(Named::Small) => Self::SMALL,
            Stored::Named(Named::Medium) => Self::MEDIUM,
            Stored::Named(Named::Large) => Self::LARGE,
            Stored::Named(Named::ExtraLarge) => Self::EXTRA_LARGE,
            Stored::Pixels(px) => Self::from_px(px),
        })
    }
}

/// Where `steps` Ctrl+wheel notches (positive: larger) go from `view` at `size`, along
/// [`ZoomTarget::order`]: Details, List (when `list` says the page has it), then the icon ladder.
/// Columns view and moves that end where they started stay put (`None`).
pub(crate) fn zoom(view: ViewMode, size: IconSize, steps: i32, list: bool) -> Option<ZoomTarget> {
    let start = match view {
        ViewMode::Details => ZoomTarget::Details,
        ViewMode::List => ZoomTarget::List,
        ViewMode::Icons => ZoomTarget::Icons(size),
        ViewMode::Columns => return None,
        // The photo wall zooms within itself, from the smallest size to the largest.
        ViewMode::Photos => {
            let mut at = size;
            for _ in 0..steps.unsigned_abs().min(16) {
                at = if steps > 0 {
                    at.larger().unwrap_or(at)
                } else {
                    at.smaller().unwrap_or(at)
                };
            }
            return (at != size).then_some(ZoomTarget::Photos(at));
        }
    };
    let mut at = start;
    // More notches than stops can't go further than the ends.
    for _ in 0..steps.unsigned_abs().min(16) {
        at = at.step(steps > 0, list);
    }
    (at != start).then_some(at)
}

impl Explorer {
    /// The grid's tile metrics at the current icon size.
    pub(crate) fn tile(&self) -> theme::Tile {
        self.icons.size.tile_in(self.display.density)
    }

    /// The user picked an icon size: show Icons at that size and remember it for this folder.
    pub(crate) fn pick_icon_size(&mut self, size: IconSize, cx: &mut Context<Self>) {
        if self.view_mode == ViewMode::Icons && self.icons.size == size {
            return;
        }
        // Another layout brightens in; a size change within Icons (slider, Ctrl+wheel) is direct
        // manipulation and stays instant.
        if self.view_mode != ViewMode::Icons {
            self.view_cue.fire();
        }
        self.set_icon_size(size);
        self.set_view_mode(ViewMode::Icons, cx);
        self.remember_folder_view(cx);
        cx.notify();
    }

    /// Shows `size` without recording it anywhere.
    pub(super) fn set_icon_size(&mut self, size: IconSize) {
        if self.icons.size != size {
            self.icons.size = size;
            // Column count changes with the tile width: keep the cursor in view once it's known.
            self.icons.recenter = self.view_mode == ViewMode::Icons;
        }
    }

    pub(super) fn view_icons(&mut self, _: &ViewIcons, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_icon_size(IconSize::LARGE, cx);
    }

    pub(super) fn view_icons_xl(
        &mut self,
        _: &ViewIconsExtraLarge,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_icon_size(IconSize::EXTRA_LARGE, cx);
    }

    pub(super) fn view_icons_medium(
        &mut self,
        _: &ViewIconsMedium,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_icon_size(IconSize::MEDIUM, cx);
    }

    pub(super) fn view_icons_small(
        &mut self,
        _: &ViewIconsSmall,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_icon_size(IconSize::SMALL, cx);
    }

    /// The view switcher's Icons button: Icons at the size this folder last had.
    pub(super) fn show_icons(&mut self, cx: &mut Context<Self>) {
        self.pick_icon_size(self.icons.size, cx);
    }

    /// Registers the view switching actions (Details, the icon sizes, Columns, the tree toggle).
    pub(super) fn view_actions(
        d: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        d.on_action(cx.listener(Self::unless_asking(Self::view_details)))
            .on_action(cx.listener(Self::unless_asking(Self::view_icons)))
            .on_action(cx.listener(Self::unless_asking(Self::view_icons_xl)))
            .on_action(cx.listener(Self::unless_asking(Self::view_icons_medium)))
            .on_action(cx.listener(Self::unless_asking(Self::view_icons_small)))
            .on_action(cx.listener(Self::unless_asking(Self::toggle_tree)))
            .on_action(cx.listener(Self::unless_asking(Self::view_columns)))
            .on_action(cx.listener(Self::unless_asking(Self::view_photos)))
            .on_action(cx.listener(Self::unless_asking(Self::view_list)))
    }

    /// Decode size for grid thumbnails at the current icon size and display scale.
    pub(crate) fn thumbnail_px(&self) -> u32 {
        arke_core::thumbs::source_size(f32::from(self.tile().image), self.measured.ui_scale)
    }
}

/// A list whose items are drawn larger or smaller with Ctrl+wheel and a touchpad's pinch.
pub(crate) trait ZoomList: Sized + 'static {
    /// What is left over of a notch, or `None` where nothing zooms now: the list scrolls.
    fn zoom_carry(&mut self) -> Option<&mut f32>;

    /// Goes `steps` larger (smaller where negative), never by none.
    fn zoom_by(&mut self, steps: i32, cx: &mut Context<Self>);

    /// Ctrl+wheel over the list. Returns whether the event was used (so the list doesn't scroll).
    fn on_zoom_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) -> bool {
        self.zoom_by_notches(wheel_notches(event.delta, lines_per_notch()), cx)
    }

    /// A pinch on a precision touchpad (Direct Manipulation reports it as a pinch, not as a
    /// wheel): its scale changes add up to the same notches as Ctrl+wheel. Returns whether the
    /// event was used.
    fn on_zoom_pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) -> bool {
        if event.phase == TouchPhase::Started
            && let Some(carry) = self.zoom_carry()
        {
            // A gesture starts from nothing, whatever a wheel left over.
            *carry = 0.;
        }
        self.zoom_by_notches(event.delta / PINCH_PER_STEP, cx)
    }

    /// Adds `notches` to what is carried over and steps the size by the whole ones.
    fn zoom_by_notches(&mut self, notches: f32, cx: &mut Context<Self>) -> bool {
        let Some(carry) = self.zoom_carry() else {
            return false;
        };
        let steps = take_steps(carry, notches);
        if steps != 0 {
            self.zoom_by(steps, cx);
        }
        true
    }

    /// Invisible layer over the list that takes Ctrl+wheel before the list scrolls (capture phase).
    /// Only where the list is in reach of the pointer: capture listeners hear the whole window,
    /// so a card over the list (Quick Look open on the other side of a split tab) has to be
    /// told apart by its hitbox, which blocks the one behind it (#1802).
    fn render_zoom_capture(cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                let target = this;
                let pinch_target = target.clone();
                let pinch_hitbox = hitbox.clone();
                window.on_mouse_event(move |e: &PinchEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture
                        || !pinch_hitbox.contains(&e.position)
                        || !pinch_hitbox.should_handle_scroll(window)
                    {
                        return;
                    }
                    if pinch_target.update(cx, |this, cx| this.on_zoom_pinch(e, cx)) {
                        cx.stop_propagation();
                    }
                });
                window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture
                        || !e.modifiers.control
                        || e.modifiers.alt
                        || e.modifiers.shift
                        || !hitbox.contains(&e.position)
                        || !hitbox.should_handle_scroll(window)
                    {
                        return;
                    }
                    if target.update(cx, |this, cx| this.on_zoom_wheel(e, cx)) {
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }
}

impl ZoomList for Explorer {
    /// Quick Look covers the list and zooms its own preview. The column view doesn't zoom: the
    /// wheel scrolls it.
    fn zoom_carry(&mut self) -> Option<&mut f32> {
        let scrolls = self.quick_look.open
            || (self.search.mode && !self.search_grid_active())
            || self.view_mode == ViewMode::Columns;
        (!scrolls).then_some(&mut self.icons.wheel)
    }

    fn zoom_by(&mut self, steps: i32, cx: &mut Context<Self>) {
        match zoom(self.view_mode, self.icons.size, steps, true) {
            Some(ZoomTarget::Icons(size)) => self.pick_icon_size(size, cx),
            Some(ZoomTarget::Photos(size)) => self.pick_photo_size(size, cx),
            Some(layout @ (ZoomTarget::Details | ZoomTarget::List)) => {
                let mode = if layout == ZoomTarget::List {
                    ViewMode::List
                } else {
                    ViewMode::Details
                };
                self.set_view_mode(mode, cx);
                self.remember_folder_view(cx);
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pointer wheel's lines are notches times the system's lines per notch, which is divided
    /// out (#2292): a notch is one step whatever the setting, and a coalesced fast spin of two or
    /// three notches is two or three steps.
    #[test]
    fn lines_are_divided_by_the_lines_per_notch() {
        let lines = |y: f32, per: f32| wheel_notches(ScrollDelta::Lines(gpui::point(0., y)), per);
        assert_eq!(lines(3., 3.), 1., "default setting, one notch");
        assert_eq!(
            lines(9., 3.),
            3.,
            "a spin Windows coalesced into three notches"
        );
        assert_eq!(lines(-10., 5.), -2., "a raised setting");
        assert_eq!(lines(1., 1.), 1.);
        assert_eq!(lines(0.75, 3.), 0.25, "a high-resolution wheel");
        let pixels = wheel_notches(
            ScrollDelta::Pixels(gpui::point(px(0.), px(PIXELS_PER_STEP))),
            3.,
        );
        assert_eq!(pixels, 1.);

        let mut carry = 0.;
        assert_eq!(take_steps(&mut carry, lines(0.5, 1.)), 0);
        assert_eq!(take_steps(&mut carry, lines(0.5, 1.)), 1);
        assert_eq!(take_steps(&mut carry, lines(-3., 3.)), -1);
        assert_eq!(take_steps(&mut carry, 100.), 16, "clamped");
        // From Details one notch is List, whatever the lines setting.
        let steps = take_steps(&mut 0., lines(3., 3.));
        assert_eq!(
            zoom(ViewMode::Details, IconSize::LARGE, steps, true),
            Some(ZoomTarget::List)
        );
    }

    #[test]
    fn wheel_walks_details_list_then_the_ladder_both_ways() {
        use IconSize as S;
        use ZoomTarget as Z;
        // One order for every caller: Details, List, then each ladder stop, and back.
        let all: Vec<Z> = Z::order(true).collect();
        assert_eq!(all.len(), 2 + S::LADDER.len());
        assert_eq!(&all[..3], [Z::Details, Z::List, Z::Icons(S::SMALL)]);
        let mut at = Z::Details;
        for want in &all[1..] {
            let to = zoom(mode_of(at), size_of(at), 1, true);
            assert_eq!(to, Some(*want), "up from {at:?}");
            at = *want;
        }
        assert_eq!(zoom(mode_of(at), size_of(at), 1, true), None, "the end");
        for want in all.iter().rev().skip(1) {
            let to = zoom(mode_of(at), size_of(at), -1, true);
            assert_eq!(to, Some(*want), "down from {at:?}");
            at = *want;
        }
        assert_eq!(zoom(mode_of(at), size_of(at), -1, true), None, "Details");
        // Notches add up along the same order.
        assert_eq!(
            zoom(ViewMode::Details, S::LARGE, 2, true),
            Some(Z::Icons(S::SMALL))
        );
        assert_eq!(
            zoom(ViewMode::Details, S::LARGE, 1, false),
            Some(Z::Icons(S::SMALL))
        );

        let icons = ViewMode::Icons;
        assert_eq!(
            zoom(icons, S::LARGE, 1, true),
            Some(Z::Icons(S::from_px(104.)))
        );
        assert_eq!(
            zoom(icons, S::LARGE, -1, true),
            Some(Z::Icons(S::from_px(76.)))
        );
        assert_eq!(zoom(icons, S::MEDIUM, -2, true), Some(Z::Icons(S::SMALL)));
        assert_eq!(zoom(icons, S::SMALL, -1, true), Some(Z::List));
        assert_eq!(zoom(icons, S::SMALL, -1, false), Some(Z::Details));
        assert_eq!(
            zoom(ViewMode::List, S::LARGE, 1, true),
            Some(Z::Icons(S::SMALL))
        );
        assert_eq!(zoom(ViewMode::List, S::LARGE, -1, true), Some(Z::Details));
        assert_eq!(zoom(icons, S::LARGE, -9, true), Some(Z::Details), "clamped");
        assert_eq!(zoom(icons, S::LARGE, 40, true), Some(Z::Icons(S::LARGEST)));
        assert_eq!(zoom(icons, S::MEDIUM, 0, true), None);
        assert_eq!(zoom(ViewMode::Columns, S::LARGE, 1, true), None);
        // A slider size between stops goes to the next stop either way.
        let between = S::from_px(92.);
        assert_eq!(
            zoom(icons, between, 1, true),
            Some(Z::Icons(S::from_px(104.)))
        );
        assert_eq!(zoom(icons, between, -1, true), Some(Z::Icons(S::LARGE)));
        // The photo wall stays the wall: it stops at the ends instead of going to Details.
        let photos = ViewMode::Photos;
        assert_eq!(
            zoom(photos, S::LARGE, 1, true),
            Some(Z::Photos(S::from_px(104.)))
        );
        assert_eq!(zoom(photos, S::SMALL, -1, true), None, "smallest already");
        assert_eq!(zoom(photos, S::MEDIUM, -9, true), Some(Z::Photos(S::SMALL)));
        assert_eq!(zoom(photos, S::LARGEST, 3, true), None);
    }

    fn mode_of(at: ZoomTarget) -> ViewMode {
        match at {
            ZoomTarget::Details => ViewMode::Details,
            ZoomTarget::List => ViewMode::List,
            ZoomTarget::Icons(_) => ViewMode::Icons,
            ZoomTarget::Photos(_) => ViewMode::Photos,
        }
    }

    fn size_of(at: ZoomTarget) -> IconSize {
        match at {
            ZoomTarget::Icons(size) | ZoomTarget::Photos(size) => size,
            _ => IconSize::LARGE,
        }
    }

    #[test]
    fn wheel_ends_and_big_jumps() {
        use IconSize as S;
        use ZoomTarget as Z;
        let icons = ViewMode::Icons;
        assert_eq!(
            zoom(icons, S::EXTRA_LARGE, 1, true),
            Some(Z::Icons(S::from_px(224.)))
        );
        assert_eq!(zoom(icons, S::LARGEST, 1, true), None, "largest already");
        assert_eq!(zoom(ViewMode::Details, S::LARGE, -1, true), None, "Details");
        assert_eq!(
            zoom(ViewMode::Details, S::LARGE, 3, true),
            Some(Z::Icons(S::from_px(56.)))
        );
    }

    #[test]
    fn named_sizes_keep_their_tiles_and_sizes_between_grow_smoothly() {
        for (size, tile) in ANCHORS {
            assert_eq!(size.tile(), tile, "{size:?}");
        }
        let all: Vec<IconSize> = (0..=200)
            .map(|i| IconSize::from_fraction(i as f32 / 200.))
            .collect();
        assert_eq!(all.first(), Some(&IconSize::SMALL));
        assert_eq!(all.last(), Some(&IconSize::LARGEST));
        for pair in all.windows(2) {
            let (a, b) = (pair[0].tile(), pair[1].tile());
            assert!(a.w <= b.w && a.h <= b.h && a.image <= b.image && a.icon <= b.icon);
        }
        for size in &all {
            let t = size.tile();
            assert!(
                t.image < t.w && t.image < t.h,
                "{size:?}: image fits its tile"
            );
            assert!(t.icon <= t.image, "{size:?}: kind icon fits the image area");
        }
        assert!(IconSize::LADDER.windows(2).all(|w| w[0] < w[1]));
        assert!(ANCHORS.iter().all(|(s, _)| IconSize::LADDER.contains(s)));
    }

    #[test]
    fn slider_positions_snap_and_round_trip() {
        assert_eq!(IconSize::from_px(89.), IconSize::LARGE);
        assert_eq!(IconSize::from_px(91.), IconSize::from_px(92.));
        assert_eq!(IconSize::from_px(10.), IconSize::SMALL);
        assert_eq!(IconSize::from_px(1e6), IconSize::LARGEST);
        assert_eq!(IconSize::from_px(f32::NAN), IconSize::LARGEST);
        for size in IconSize::LADDER {
            assert_eq!(IconSize::from_fraction(size.fraction()), size);
        }
    }

    #[test]
    fn named_sizes_are_stored_by_name_others_in_pixels() {
        let json = |s: IconSize| serde_json::to_string(&s).unwrap();
        assert_eq!(json(IconSize::SMALL), r#""small""#);
        assert_eq!(json(IconSize::EXTRA_LARGE), r#""extra_large""#);
        assert_eq!(json(IconSize::from_px(120.)), "120");
        let back = |text: &str| serde_json::from_str::<IconSize>(text).unwrap();
        assert_eq!(back(r#""large""#), IconSize::LARGE);
        assert_eq!(back(r#""medium""#), IconSize::MEDIUM);
        assert_eq!(back("120.0"), IconSize::from_px(120.));
        assert_eq!(back("121"), IconSize::from_px(120.), "snapped");
        assert_eq!(back("5000"), IconSize::LARGEST, "clamped");
        assert_eq!(json(IconSize::LARGEST), "256");
        assert!(serde_json::from_str::<IconSize>(r#""huge""#).is_err());
    }
}
