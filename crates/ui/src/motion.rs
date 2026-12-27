// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Transition animations and their timing tokens.
//!
//! Every animation in Arke uses one of these durations and easings:
//!
//! - [`FAST`] (120 ms): a control changing state in place (switch thumb, a chevron turning).
//! - [`MENU`] (80 ms): a context menu, submenu, dropdown list or tooltip appearing. A short fade
//!   in place, no slide, like Windows 11 menus: a menu is opened to pick from right away, so it
//!   shouldn't travel.
//! - [`BASE`] (180 ms): a surface entering or moving: flyouts, dialogs, toasts, Quick Look,
//!   panels, the sidebar expanding, a new split pane, the view switch crossfade, tabs and tiles
//!   sliding after a reorder.
//! - [`EXIT`] (120 ms): a surface leaving after it was dismissed. Shorter than entering, so closing
//!   never feels like waiting.
//! - [`FLASH`] (1600 ms): a one-off highlight fading out (a folder that was just pinned).
//!
//! Entering eases out ([`ease_out`]: fast start, soft landing). A panel sliding by its own width
//! (the sidebar) eases out more gently ([`drawer`]), so the slide is seen. Leaving moves away
//! eased in ([`ease_in`]) but fades linearly, so it visibly starts on the very next frame (an
//! eased-in fade stays near full opacity for its first half and reads as a delay).
//! Offsets are [`NUDGE`] (flyouts dropping from their button), [`SLIDE`] (the palette) and
//! [`SLIDE_LG`] (Quick Look card, preview pane, a new split pane). Menus, dropdown lists and
//! tooltips don't move, entering or leaving; dialogs fade in and out where they are, with their
//! veil: a modal over a veil is seen at once without travelling. Whatever moves is laid out in its
//! final place at once: only its offset and opacity animate, so it can be used (and the content
//! beside it has its new size) from the first frame.
//!
//! Nothing that should be instant is animated: folder switches, tab switches, list navigation,
//! selection, typing, scrolling, resizing by drag. Hover and press styles are instant too (GPUI has
//! no style transitions, and Windows list hover is immediate). The one thing that moves with a
//! switch is the sidebar's highlight of the current folder or tab ([`Glide`]): the switch is done
//! at once, the highlight travels to it over [`BASE`].
//!
//! Exits: GPUI drops an element as soon as render stops returning it, so a surface that fades out is
//! kept as a [`Leaving`] ghost. The real state closes at once (focus, key bindings and every "is it
//! open" check see it closed); the ghost is only drawn, under a cover that takes its clicks (see
//! [`leave`]), for [`EXIT`], then a timer drops it. Choosing something (a menu command, a dialog
//! button) closes instantly; only dismissing (Escape, clicking outside, the toggle button) fades.
//!
//! Reduced motion: the app reads Windows "Animation effects" and hands it to
//! [`set_system_setting`] (at startup and whenever a window is activated), and mirrors it into
//! `App::set_reduce_motion`, so every `with_animation` draws its final state at once, and no ghosts
//! are made.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, Context, ElementId, InteractiveElement,
    IntoElement, ParentElement, Pixels, Point, Rgba, Styled, Window, div, px,
};

/// A control changing state in place.
pub const FAST: Duration = Duration::from_millis(120);
/// A context menu appearing.
pub(crate) const MENU: Duration = Duration::from_millis(80);
/// A surface entering or moving.
pub(crate) const BASE: Duration = Duration::from_millis(180);
/// A dismissed surface leaving.
pub const EXIT: Duration = Duration::from_millis(120);
/// A one-off highlight fading out.
pub const FLASH: Duration = Duration::from_millis(1600);

/// Entrance offset for flyouts dropping from their button.
pub const NUDGE: f32 = 4.;
/// Entrance offset for the palette.
pub const SLIDE: f32 = 8.;
/// Entrance offset for large surfaces (Quick Look card, preview pane).
pub const SLIDE_LG: f32 = 12.;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Records the Windows animation setting ("Animation effects"), read by the app.
pub fn set_system_setting(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests: animate anyway (to check exit ghosts and other timing logic).
#[cfg(any(test, feature = "test-support"))]
pub fn force_for_test(on: bool) {
    FORCED.set(on);
}

/// Whether to animate now. Never in tests (unless forced), so frames are deterministic.
pub fn enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        FORCED.get()
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        ENABLED.load(Ordering::Relaxed)
    }
}

/// Decelerating curve for entering: quick start, soft landing (quintic).
pub fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(5)
}

/// Decelerating curve for a panel sliding by its own width (cubic). Over a couple of hundred pixels
/// [`ease_out`] covers two thirds of the way in the first two frames, which reads as a jump.
pub fn ease_out_soft(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// A spring a little under critical damping: it passes the target by about a tenth, comes back
/// a hair short and settles, as a soft thing that is pushed into a new shape (a dragged favorite
/// changing between a tile and a row). 0 at the start, 1 at the end; between, it may leave
/// [0, 1], so use it only for sizes and places, never for opacity.
pub fn spring(t: f32) -> f32 {
    const ZETA: f32 = 0.55;
    const OMEGA: f32 = 11.;
    if t >= 1. {
        return 1.;
    }
    let damped = OMEGA * (1. - ZETA * ZETA).sqrt();
    let decay = (-ZETA * OMEGA * t).exp();
    1. - decay * ((damped * t).cos() + ZETA * OMEGA / damped * (damped * t).sin())
}

/// Accelerating curve for leaving: starts gently, then goes (quadratic).
pub(crate) fn ease_in(t: f32) -> f32 {
    t * t
}

/// Surfaces entering or moving ([`BASE`], eased out).
pub fn enter() -> Animation {
    Animation::new(BASE).with_easing(ease_out)
}

/// A panel sliding in by its own width, the sidebar ([`BASE`], eased with [`ease_out_soft`]).
pub fn drawer() -> Animation {
    Animation::new(BASE).with_easing(ease_out_soft)
}

/// A context menu appearing ([`MENU`], eased out: most of the fade lands on the first frame, so
/// it reads as instant without popping). Draw it with [`fade_in`].
pub fn menu_enter() -> Animation {
    Animation::new(MENU).with_easing(ease_out)
}

/// A control changing state in place ([`FAST`], eased out).
pub fn fast() -> Animation {
    Animation::new(FAST).with_easing(ease_out)
}

/// A dismissed surface leaving ([`EXIT`], linear progress: [`slide_out`] eases the motion in).
pub fn exit() -> Animation {
    Animation::new(EXIT)
}

/// Element at progress `t` (0 to 1): fades in and slides from offset (`dx`, `dy`) into place.
///
/// The offset is set with `left` and `top`: on an element placed with `right` or `bottom` (a corner
/// card) it would pin the element to the top left instead, so animate a child of the placed box
/// ([`corner_card`]).
pub fn slide_in<E: Styled>(el: E, t: f32, dx: f32, dy: f32) -> E {
    if !enabled() {
        return el;
    }
    el.opacity(t.clamp(0., 1.))
        .left(px(dx * (1. - t)))
        .top(px(dy * (1. - t)))
}

/// Element at progress `t` (0 to 1): fades in where it is.
pub fn fade_in<E: Styled>(el: E, t: f32) -> E {
    if !enabled() {
        return el;
    }
    el.opacity(t.clamp(0., 1.))
}

/// A card in the window's bottom right corner (the first-run card, the update notice), 360 px wide.
/// The box is placed here; the card inside it may slide in, since its offsets move it within the box.
pub fn corner_card(card: impl IntoElement) -> AnyElement {
    gpui::div()
        .absolute()
        .bottom(crate::theme::s_16())
        .right(crate::theme::s_16())
        .w(crate::theme::scaled_px(360.))
        .child(card)
        .into_any_element()
}

/// Element at progress `t` (0 to 1, linear): fades out while sliding (eased in) toward offset
/// (`dx`, `dy`).
pub fn slide_out<E: Styled>(el: E, t: f32, dx: f32, dy: f32) -> E {
    if !enabled() {
        return el;
    }
    let moved = ease_in(t);
    el.opacity((1. - t).clamp(0., 1.))
        .left(px(dx * moved))
        .top(px(dy * moved))
}

/// Fade `el` in on appearance (sliding from the offset). Replays when `id` changes or the element is
/// mounted again, so only use it for surfaces that appear because the user opened them.
pub fn appear<E>(el: E, id: impl Into<ElementId>, dx: f32, dy: f32) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if !enabled() {
        return el.into_any_element();
    }
    el.with_animation(id, enter(), move |el, t| slide_in(el, t, dx, dy))
        .into_any_element()
}

/// A dismissed surface fading out toward (`dx`, `dy`), drawn [`inert`].
pub fn leave<E>(el: E, id: impl Into<ElementId>, dx: f32, dy: f32) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    inert(el.with_animation(id, exit(), move |el, t| slide_out(el, t, dx, dy)))
}

/// `el` under a transparent cover that takes the pointer, so a ghost's rows and buttons don't
/// highlight or run anything while it fades. GPUI has no way to switch hit testing off for a
/// subtree, and a ghost is drawn by the same code as the live surface, handlers included.
pub fn inert(el: impl IntoElement) -> AnyElement {
    div()
        .relative()
        .child(el)
        .child(
            div()
                .id("leaving-cover")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude(),
        )
        .into_any_element()
}

/// A transition the user just started (switching the view, opening the preview pane). The element
/// animates only while the cue is fresh, so mounting it again later (switching tabs, a folder with
/// the pane already open) draws it in place instead of replaying the entrance. It is drawn from
/// the cue's own clock by styling the element in place ([`Cue::slide`], [`drop_in`]), never by
/// wrapping it in an animation for a while: taking the wrapper away mounts everything inside anew,
/// and a press made before that frame would lose its release.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cue {
    serial: u64,
    at: Option<Instant>,
}

impl Cue {
    /// The user started the transition now (no-op when animations are off).
    pub fn fire(&mut self) {
        if enabled() {
            self.serial += 1;
            self.at = Some(Instant::now());
        }
    }

    /// Tests: play the transition from now (`true`) or have it over (`false`), without firing
    /// again.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_playing_for_test(&mut self, playing: bool) {
        self.at = playing.then(Instant::now);
    }

    /// Changes each time the cue fires: an animation id that replays per transition.
    pub const fn serial(&self) -> u64 {
        self.serial
    }

    /// Whether the transition is still playing at `now`.
    pub fn live_at(&self, now: Instant) -> bool {
        self.at
            .is_some_and(|at| now.saturating_duration_since(at) < BASE + Duration::from_millis(60))
    }

    /// `el` entering over [`BASE`] (fading in from offset `dx`, `dy`, progress eased with `ease`),
    /// styled in place: the element tree is the same while it plays and afterwards, so nothing in
    /// it is mounted anew when it ends. Asks `window` for the next frame while it plays (call it
    /// while rendering the view that owns the cue) and for none afterwards.
    pub fn slide<E: Styled>(
        &self,
        el: E,
        window: &Window,
        ease: fn(f32) -> f32,
        dx: f32,
        dy: f32,
    ) -> E {
        if let Some(t) = self.progress_at(Instant::now()) {
            window.request_animation_frame();
            slide_in(el, ease(t), dx, dy)
        } else {
            el
        }
    }

    /// [`Cue::progress_at`] now, for drawing code that has no `Window`: while it is `Some`, the
    /// view that owns the cue has to ask for the next frame itself.
    pub fn progress(&self) -> Option<f32> {
        self.progress_at(Instant::now())
    }

    /// Linear progress (0 to 1) through [`BASE`] of the transition at `now`; `None` before it
    /// fired and once it is over.
    pub(crate) fn progress_at(&self, now: Instant) -> Option<f32> {
        let elapsed = now.saturating_duration_since(self.at?);
        (elapsed < BASE).then(|| elapsed.as_secs_f32() / BASE.as_secs_f32())
    }
}

/// Icons that grow while something they take is dragged over them, and spring back once it leaves
/// or is let go. Kept by the view that draws them; an icon nothing was dragged over costs a lookup.
#[derive(Default)]
pub struct Swell {
    /// The icons grown or still going back, by key: whether a drag is over it, and since when.
    icons: std::cell::RefCell<std::collections::HashMap<gpui::SharedString, (bool, Cue)>>,
}

impl Swell {
    /// How much larger an icon is under a drag.
    const GROWN: f32 = 1.25;

    /// How large the icon `key` is drawn now, `over`: a drag it takes is over it. While the second
    /// is true it is on its way, and the view has to ask for the next frame.
    pub fn scale(&self, key: &gpui::SharedString, over: bool) -> (f32, bool) {
        let mut icons = self.icons.borrow_mut();
        if !over && !icons.contains_key(key) {
            return (1., false);
        }
        let (was, cue) = icons.entry(key.clone()).or_default();
        if *was != over {
            *was = over;
            cue.fire();
        }
        let (from, to) = if over {
            (1., Self::GROWN)
        } else {
            (Self::GROWN, 1.)
        };
        if let Some(t) = cue.progress() {
            return ((to - from).mul_add(spring(t), from), true);
        }
        if !over {
            icons.remove(key);
        }
        (to, false)
    }
}

/// What was let go at `from` on an icon that takes it ([`Swell`]), shrinking into that icon: at
/// linear progress `t` of the cue fired as it was let go, drawn by `draw` at a size (`size` at
/// first), over everything. Put in the icon's box, which must be `relative`: it ends in the middle
/// of it. Only in the window it was let go in, not in another one's icon of the same place. What
/// the drop does never waits for this.
pub fn shrink_into(
    t: f32,
    (window_id, from): (gpui::WindowId, gpui::Point<gpui::Pixels>),
    size: gpui::Pixels,
    draw: impl FnOnce(gpui::Pixels) -> AnyElement,
) -> AnyElement {
    /// How large it is as it goes, and from where on it fades.
    const LEFT: f32 = 0.24;
    const FADES: f32 = 0.7;
    let way = 2.0_f32.mul_add(-t, 3.) * t * t;
    let size = size * (1. - LEFT).mul_add(-way, 1.);
    let faint = 0.9_f32.mul_add(-((t - FADES) / (1. - FADES)).max(0.), 1.);
    let picture = div().opacity(faint).child(draw(size)).into_any_element();
    let layer = gpui::canvas(
        move |bounds, window, cx| {
            if window.window_handle().window_id() != window_id {
                return None;
            }
            let to = bounds.center();
            let at = gpui::point(
                from.x + (to.x - from.x) * way - size / 2.,
                from.y + (to.y - from.y) * way - size / 2.,
            );
            let mut picture = picture;
            let room = gpui::size(size, size).map(gpui::AvailableSpace::Definite);
            picture.prepaint_as_root(at, room, window, cx);
            Some(picture)
        },
        |_, picture, window, cx| {
            if let Some(mut picture) = picture {
                picture.paint(window, cx);
            }
        },
    );
    gpui::deferred(layer.absolute().top_0().left_0().size_full())
        .with_priority(1)
        .into_any_element()
}

/// How large an icon that has just come is drawn at linear progress `t`: it springs in from small.
pub fn arrive(t: f32) -> f32 {
    const FROM: f32 = 0.3;
    (1. - FROM).mul_add(spring(t), FROM)
}

/// Rows just revealed under their heading (a tree node, a sidebar section, the Shelf) at linear
/// progress `t` of a cue: each fades in as it drops from [`NUDGE`] above, eased out. The box each
/// row is put in has no id, so nothing inside it is mounted anew when the rows are drawn without
/// it again: a click on a row during the transition still lands.
pub fn drop_in(rows: Vec<AnyElement>, t: f32) -> impl Iterator<Item = AnyElement> {
    let t = ease_out(t);
    rows.into_iter()
        .map(move |row| slide_in(div().child(row), t, 0., -NUDGE).into_any_element())
}

static NEXT_LEAVING: AtomicU64 = AtomicU64::new(1);

/// A surface that was dismissed and is fading out: what it needs to draw itself once more. The
/// owner keeps it in an `Option<Leaving<T>>` next to the real state and draws it with [`leave`].
pub struct Leaving<T> {
    /// What the surface showed when it was dismissed.
    pub value: T,
    serial: u64,
}

impl<T: 'static> Leaving<T> {
    /// Start fading `value` out: stores the ghost in `slot(view)` and drops it after [`EXIT`]. Does
    /// nothing (the surface just vanishes) when animations are off.
    pub fn start<V: 'static>(
        view: &mut V,
        value: T,
        slot: fn(&mut V) -> &mut Option<Self>,
        cx: &mut Context<V>,
    ) {
        if !enabled() {
            return;
        }
        let serial = NEXT_LEAVING.fetch_add(1, Ordering::Relaxed);
        *slot(view) = Some(Self { value, serial });
        cx.spawn(async move |this, cx| {
            // One frame of slack: the exit animation starts on the next frame, not right now.
            cx.background_executor()
                .timer(EXIT + Duration::from_millis(20))
                .await;
            let _ = this.update(cx, |view, cx| {
                let ghost = slot(view);
                if ghost.as_ref().is_some_and(|g| g.serial == serial) {
                    *ghost = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// [`Self::start`] for a ghost kept in something the view may drop meanwhile (a page that
    /// can be closed): `slot` finds its place, `None` once that is gone (and then there is no
    /// ghost).
    pub fn start_in<V: 'static>(
        view: &mut V,
        value: T,
        slot: fn(&mut V) -> Option<&mut Option<Self>>,
        cx: &mut Context<V>,
    ) {
        if !enabled() {
            return;
        }
        let Some(place) = slot(view) else {
            return;
        };
        let serial = NEXT_LEAVING.fetch_add(1, Ordering::Relaxed);
        *place = Some(Self { value, serial });
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(EXIT + Duration::from_millis(20))
                .await;
            let _ = this.update(cx, |view, cx| {
                if let Some(ghost) = slot(view)
                    && ghost.as_ref().is_some_and(|g| g.serial == serial)
                {
                    *ghost = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Animation id for this ghost, so the next ghost of the same surface replays the exit.
    pub fn id(&self, name: &'static str) -> ElementId {
        ElementId::NamedInteger(name.into(), self.serial)
    }
}

/// Fraction of a [`BASE`] slide (eased out) still ahead `elapsed` after it started: 1 at the start,
/// 0 once done. A slide that is retargeted mid-way adds `offset * remaining` to its new offset, so
/// the element continues from where it is drawn instead of jumping.
pub fn remaining(elapsed: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / BASE.as_secs_f32()).clamp(0., 1.);
    1. - ease_out(t)
}

/// A slide in progress: its starting offset and when it started.
#[derive(Clone, Copy, Debug)]
pub struct Slide<T> {
    /// The offset it starts from (and eases back to zero from).
    pub from: T,
    /// When it started.
    pub started: Instant,
}

impl<T> Slide<T> {
    /// Whether it is still moving at `now` (with a frame of slack). A finished slide must not be
    /// drawn with its animation again: an element mounted anew would replay it from the start.
    pub fn live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) < BASE + Duration::from_millis(60)
    }
}

impl Slide<f32> {
    /// Offset still to cover at `now`.
    pub fn left(&self, now: Instant) -> f32 {
        self.from * remaining(now.saturating_duration_since(self.started))
    }
}

impl Slide<(f32, f32)> {
    /// Offset still to cover at `now`.
    pub fn left(&self, now: Instant) -> (f32, f32) {
        let r = remaining(now.saturating_duration_since(self.started));
        (self.from.0 * r, self.from.1 * r)
    }
}

/// Items of a list or a grid that slide to their new places when it changes under a drag,
/// wherever the change moved them (a reorder, an item coming or going before them), across and
/// down alike: rows, tiles, cards and tabs on top. Each item is drawn through [`Flip::row`],
/// which notes where it was drawn; [`Flip::moved`] says the list is about to change, and on the
/// next frame each item that moved starts from where it was drawn before. Items are laid out in
/// their final place at once: only the drawing moves.
///
/// Let go, the dragged item glides into its place from where its copy under the pointer was
/// ([`Flip::settle`]).
///
/// Off until [`Flip::start`] (and once [`Flip::stop`]ped, after its slides end): then items are
/// drawn as they are, with nothing noted.
pub struct Flip<K> {
    state: std::cell::RefCell<FlipState<K>>,
}

/// An item let go: where the pointer was, where it had taken hold of the item (from its top left
/// corner) and how much bigger its copy under the pointer was drawn.
#[derive(Clone, Copy, Debug)]
struct Settle {
    mouse: Point<Pixels>,
    grab: Point<Pixels>,
    scale: f32,
}

/// Where each item was drawn (its top left corner, with its slide).
type Spots<K> = std::collections::HashMap<K, (f32, f32)>;

struct FlipState<K> {
    on: bool,
    /// Where each item was drawn last frame.
    drawn: Spots<K>,
    /// Taken by [`Flip::moved`]: where the items were before the change. Kept for one frame.
    before: Option<(Spots<K>, bool)>,
    slides: std::collections::HashMap<K, Slide<(f32, f32)>>,
    /// The item let go ([`Flip::settle`]): it glides in when it is next drawn. Kept for one frame.
    settle: Option<(K, Settle, bool)>,
    /// Tests: the slides started since the last [`Flip::moved`], by item, however long ago:
    /// what a test checks of a reorder doesn't depend on how fast the machine draws.
    #[cfg(any(test, feature = "test-support"))]
    started: std::collections::HashMap<K, (f32, f32)>,
}

impl<K> Default for Flip<K> {
    fn default() -> Self {
        Self {
            state: std::cell::RefCell::new(FlipState {
                on: false,
                drawn: std::collections::HashMap::new(),
                before: None,
                slides: std::collections::HashMap::new(),
                settle: None,
                #[cfg(any(test, feature = "test-support"))]
                started: std::collections::HashMap::new(),
            }),
        }
    }
}

/// How far a dropped item is from its place `home`: from its copy under the pointer at `mouse`
/// (taken hold of at `grab`, drawn `scale` times the item's size around that point) to the place,
/// center to center.
pub fn settle_offset(
    mouse: Point<Pixels>,
    grab: Point<Pixels>,
    home: Bounds<Pixels>,
    scale: f32,
) -> (f32, f32) {
    let axis = |mouse: Pixels, grab: Pixels, start: Pixels, len: Pixels| -> f32 {
        let (mouse, grab, start, len) = (
            f32::from(mouse),
            f32::from(grab),
            f32::from(start),
            f32::from(len),
        );
        // The copy's center: the pointer, less the grab point and plus half the size, all scaled.
        let lifted = scale.mul_add(len / 2. - grab, mouse);
        lifted - (start + len / 2.)
    };
    (
        axis(mouse.x, grab.x, home.origin.x, home.size.width),
        axis(mouse.y, grab.y, home.origin.y, home.size.height),
    )
}

impl<K: Eq + std::hash::Hash + Clone + 'static> Flip<K> {
    /// A drag starts: items note where they are drawn.
    pub fn start(&self) {
        let mut st = self.state.borrow_mut();
        st.on = true;
        st.drawn.clear();
        st.before = None;
        st.slides.clear();
        st.settle = None;
    }

    /// The drag ended: slides still running finish, nothing new is noted.
    pub fn stop(&self) {
        self.state.borrow_mut().on = false;
    }

    /// The list is about to change: the items that move slide from where they are drawn now.
    pub fn moved(&self) {
        if !enabled() {
            return;
        }
        let mut st = self.state.borrow_mut();
        if !st.drawn.is_empty() {
            st.before = Some((st.drawn.clone(), false));
        }
        #[cfg(any(test, feature = "test-support"))]
        st.started.clear();
    }

    /// Item `key` was let go with the pointer at `mouse`, its copy taken hold of at `grab` and
    /// drawn `scale` times its size: next time it is drawn, it glides from there into its place.
    pub fn settle(&self, key: K, mouse: Point<Pixels>, grab: Point<Pixels>, scale: f32) {
        if !enabled() {
            return;
        }
        let mut st = self.state.borrow_mut();
        // Its own glide, not one from the last change.
        if let Some((before, _)) = st.before.as_mut() {
            before.remove(&key);
        }
        st.settle = Some((key, Settle { mouse, grab, scale }, false));
    }

    /// Called once a frame, before the items are built: the positions taken by [`Self::moved`]
    /// and the item let go are used by the frame after it only, and finished slides go.
    pub fn frame(&self) {
        let mut st = self.state.borrow_mut();
        match &mut st.before {
            Some((_, seen)) if *seen => st.before = None,
            Some((_, seen)) => *seen = true,
            None => {}
        }
        match &mut st.settle {
            Some((_, _, seen)) if *seen => st.settle = None,
            Some((_, _, seen)) => *seen = true,
            None => {}
        }
        let now = Instant::now();
        st.slides.retain(|_, s| s.live(now));
        if !st.on && st.before.is_none() && st.slides.is_empty() && st.settle.is_none() {
            st.drawn.clear();
        }
    }

    /// Whether items are drawn through [`Self::row`] now: during a drag and while slides run.
    pub fn wanted(&self) -> bool {
        let st = self.state.borrow();
        st.on || st.before.is_some() || !st.slides.is_empty() || st.settle.is_some()
    }

    /// `child`, the item known as `key`, drawn where it slides (or as it is when not
    /// [`Self::wanted`]).
    pub fn row(self: &std::rc::Rc<Self>, key: K, child: AnyElement) -> AnyElement {
        if !self.wanted() {
            return child;
        }
        FlipRow {
            key,
            flip: std::rc::Rc::clone(self),
            child,
        }
        .into_any_element()
    }

    /// The item `key` is laid out at `bounds`: how far from there it is drawn now.
    fn place(&self, key: &K, bounds: Bounds<Pixels>) -> (f32, f32) {
        let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        let now = Instant::now();
        let mut st = self.state.borrow_mut();
        let was = st
            .before
            .as_mut()
            .and_then(|(before, _)| before.remove(key));
        if let Some((wx, wy)) = was {
            if (wx - x).abs() > 0.5 || (wy - y).abs() > 0.5 {
                #[cfg(any(test, feature = "test-support"))]
                st.started.insert(key.clone(), (wx - x, wy - y));
                st.slides.insert(
                    key.clone(),
                    Slide {
                        from: (wx - x, wy - y),
                        started: now,
                    },
                );
            } else {
                st.slides.remove(key);
            }
        }
        if st.settle.as_ref().is_some_and(|(k, ..)| k == key)
            && let Some((_, settle, _)) = st.settle.take()
        {
            let from = settle_offset(settle.mouse, settle.grab, bounds, settle.scale);
            if from.0.abs() > 0.5 || from.1.abs() > 0.5 {
                #[cfg(any(test, feature = "test-support"))]
                st.started.insert(key.clone(), from);
                st.slides.insert(key.clone(), Slide { from, started: now });
            }
        }
        let (dx, dy) = st
            .slides
            .get(key)
            .filter(|s| s.live(now))
            .map_or((0., 0.), |s| s.left(now));
        if st.on {
            st.drawn.insert(key.clone(), (x + dx, y + dy));
        }
        (dx, dy)
    }

    /// Tests: where the item `key` slid from after the last change of order, if it moved. Kept
    /// however long ago it started, so a slow test machine sees the same as a fast one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sliding_from(&self, key: &K) -> Option<(f32, f32)> {
        self.state.borrow().started.get(key).copied()
    }

    /// Tests: the items that slid after the last change of order (see [`Self::sliding_from`]).
    #[cfg(any(test, feature = "test-support"))]
    pub fn sliding(&self) -> Vec<K> {
        self.state.borrow().started.keys().cloned().collect()
    }
}

/// An item drawn through [`Flip::row`]: laid out as its child is, drawn moved by its slide.
struct FlipRow<K> {
    key: K,
    flip: std::rc::Rc<Flip<K>>,
    child: AnyElement,
}

impl<K: Eq + std::hash::Hash + Clone + 'static> gpui::Element for FlipRow<K> {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        // The child's own layout: the item takes the same place as without the wrapper.
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (dx, dy) = self.flip.place(&self.key, bounds);
        if dx != 0. || dy != 0. {
            window.request_animation_frame();
        }
        window.with_element_offset(gpui::point(px(dx), px(dy)), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// How the highlight of the current item is drawn: its fill and, if it has one, its outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The fill.
    pub fill: Rgba,
    /// The outline (1 px, inside).
    pub line: Option<Rgba>,
    /// The corner radius.
    pub radius: Pixels,
}

/// The highlight of a list's current item (the open folder, the active tab) moving to the new
/// one when that changes, instead of jumping. The change itself is instant (the new item is the
/// current one, the list shows it at once); only the highlight travels, over [`BASE`], eased
/// out, changing its shape and look on the way (a tile to a row).
///
/// The owner keeps one [`Glide`] per list and:
/// - calls [`Glide::target`] once a frame, before the items are built, with the current item;
/// - leaves the current item's own highlight off while [`Glide::moving`];
/// - puts [`Glide::mark`] in the current item (it notes where the item is drawn);
/// - draws [`Glide::layer`] before the list, under it, clipped to the list's scroll area: that
///   is where the travelling highlight is painted.
///
/// When nothing moves it asks for no frames, and the mark only notes a position.
pub struct Glide<K> {
    state: std::rc::Rc<std::cell::RefCell<GlideState<K>>>,
}

struct GlideState<K> {
    /// The current item, as of the last [`Glide::target`].
    key: Option<K>,
    /// Where the current item's highlight is this frame, as its mark notes while it is drawn.
    to: Option<(Bounds<Pixels>, Look)>,
    /// Where it was drawn last frame (`to`, moved on by the layer once painted).
    drawn: Option<(Bounds<Pixels>, Look)>,
    /// A move under way: where it started from and when.
    from: Option<(Bounds<Pixels>, Look, Instant)>,
}

impl<K> Default for Glide<K> {
    fn default() -> Self {
        Self {
            state: std::rc::Rc::new(std::cell::RefCell::new(GlideState {
                key: None,
                to: None,
                drawn: None,
                from: None,
            })),
        }
    }
}

impl<K: PartialEq + Clone + 'static> Glide<K> {
    /// Once a frame, before the items are built: `key` is the current item. When it changed and
    /// the last one's highlight was drawn, the highlight moves from there.
    pub fn target(&self, key: Option<&K>) {
        let mut st = self.state.borrow_mut();
        if st.key.as_ref() == key {
            return;
        }
        st.key = key.cloned();
        st.from = match (enabled(), key, st.drawn) {
            (true, Some(_), Some((bounds, look))) => Some((bounds, look, Instant::now())),
            _ => None,
        };
    }

    /// In place of [`Glide::target`] in a frame that draws the current item some other way, without
    /// the layer: the highlight is where the item is. A move under way would never end there, and
    /// the item would have none (#1588).
    pub fn rest(&self, key: Option<&K>) {
        let mut st = self.state.borrow_mut();
        st.key = key.cloned();
        (st.from, st.drawn) = (None, None);
    }

    /// Whether the highlight is on its way: the current item leaves its own off meanwhile.
    pub fn moving(&self) -> bool {
        self.state.borrow().from.is_some()
    }

    /// Notes where the current item is drawn, highlighted as `look`. Put in the item, which has
    /// to be `relative`.
    pub fn mark(&self, look: Look) -> AnyElement {
        let state = std::rc::Rc::clone(&self.state);
        gpui::canvas(
            move |bounds, _, _| state.borrow_mut().to = Some((bounds, look)),
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Where the moving highlight is painted, `clip` being the visible part of the list (its
    /// scroll area). Placed before the list, so the items are drawn over it.
    pub fn layer(&self, clip: gpui::ScrollHandle) -> AnyElement {
        let state = std::rc::Rc::clone(&self.state);
        gpui::canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let mut st = state.borrow_mut();
                // The items noted themselves while they were prepainted, before any painting.
                let to = st.to.take();
                st.drawn = to;
                let Some((from, from_look, started)) = st.from else {
                    return;
                };
                let Some((bounds, look)) = to else {
                    // The current item isn't drawn: nothing to move to.
                    st.from = None;
                    return;
                };
                let elapsed = Instant::now().saturating_duration_since(started);
                let t = (elapsed.as_secs_f32() / BASE.as_secs_f32()).min(1.);
                if t >= 1. {
                    // Drawn where it lands once more; the item draws its own from the next frame.
                    st.from = None;
                }
                drop(st);
                window.request_animation_frame();
                let k = ease_out(t);
                let lerp = |a: Pixels, b: Pixels| a + (b - a) * k;
                let at = Bounds::new(
                    gpui::point(
                        lerp(from.origin.x, bounds.origin.x),
                        lerp(from.origin.y, bounds.origin.y),
                    ),
                    gpui::size(
                        lerp(from.size.width, bounds.size.width),
                        lerp(from.size.height, bounds.size.height),
                    ),
                );
                let clear = Rgba { a: 0., ..look.fill };
                let line_from = from_look.line.unwrap_or(clear);
                let line_to = look.line.unwrap_or(clear);
                let fill = crate::theme::blend(from_look.fill, look.fill, k);
                let line = crate::theme::blend(line_from, line_to, k);
                let has_line = from_look.line.is_some() || look.line.is_some();
                let mask = gpui::ContentMask {
                    bounds: clip.bounds(),
                };
                window.with_content_mask(Some(mask), |window| {
                    window.paint_quad(gpui::quad(
                        at,
                        lerp(from_look.radius, look.radius),
                        fill,
                        if has_line { px(1.) } else { px(0.) },
                        line,
                        gpui::BorderStyle::Solid,
                    ));
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Tests: the highlight is moving, from where and to where it lands.
    #[cfg(any(test, feature = "test-support"))]
    pub fn moving_from(&self) -> Option<Bounds<Pixels>> {
        self.state.borrow().from.map(|(bounds, ..)| bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spring_overshoots_and_settles() {
        assert!(spring(0.).abs() < 1e-6, "starts at 0");
        assert!((spring(1.) - 1.).abs() < 1e-6, "ends at 1");
        let peak = (0..=100)
            .map(|i| spring(i as f32 / 100.))
            .fold(0., f32::max);
        assert!(
            peak > 1.05 && peak < 1.2,
            "passes the target a little: {peak}"
        );
        assert!((spring(0.9) - 1.).abs() < 0.02, "settled near the end");
    }

    /// An icon under a drag grows and goes back once it left; one nothing was dragged over keeps
    /// its size and is kept no note of.
    #[test]
    fn an_icon_swells_under_a_drag() {
        let swell = Swell::default();
        let (shelf, bin) = ("shelf".into(), "bin".into());
        let size = |key, over| swell.scale(key, over).0;
        assert!((size(&shelf, false) - 1.).abs() < 1e-6);
        assert!((size(&shelf, true) - Swell::GROWN).abs() < 1e-6);
        assert!((size(&bin, false) - 1.).abs() < 1e-6);
        assert_eq!(swell.icons.borrow().len(), 1);
        assert!((size(&shelf, false) - 1.).abs() < 1e-6);
        assert!(swell.icons.borrow().is_empty());

        // Animated, it is on its way first, both times.
        force_for_test(true);
        assert!(swell.scale(&shelf, true).1);
        assert!(swell.scale(&shelf, false).1);
        force_for_test(false);
    }

    #[test]
    fn easings_run_from_zero_to_one() {
        for ease in [ease_out, ease_out_soft, ease_in] {
            assert!(ease(0.).abs() < 1e-6, "starts at 0");
            assert!((ease(1.) - 1.).abs() < 1e-6, "ends at 1");
            let mut last = 0.;
            for i in 1..=20 {
                let v = ease(i as f32 / 20.);
                assert!(v >= last, "never goes back");
                last = v;
            }
        }
        // Entering is ahead of linear, leaving behind it.
        assert!(ease_out(0.5) > 0.5);
        assert!(ease_in(0.5) < 0.5);
        // A drawer is still ahead of linear, but leaves more of its slide to be seen.
        assert!(ease_out_soft(0.2) > 0.2 && ease_out_soft(0.2) < ease_out(0.2));
    }

    #[test]
    fn exits_are_shorter_than_entrances() {
        assert!(EXIT < BASE);
        assert!(FAST <= EXIT);
    }

    #[test]
    fn a_dropped_item_glides_in_from_under_the_pointer() {
        use gpui::{point, size};
        // A tile 80 x 56 at (100, 40), taken hold of at its center, drawn 1.1 times bigger.
        let home = Bounds::new(point(px(100.), px(40.)), size(px(80.), px(56.)));
        let grab = point(px(40.), px(28.));
        let near = |(dx, dy): (f32, f32), (x, y): (f32, f32)| {
            assert!((dx - x).abs() < 0.01 && (dy - y).abs() < 0.01, "{dx} {dy}");
        };
        // Let go right over its place: nothing to cover.
        near(
            settle_offset(point(px(140.), px(68.)), grab, home, 1.1),
            (0., 0.),
        );
        // 30 to the right of it and 20 down: it starts from there.
        near(
            settle_offset(point(px(170.), px(88.)), grab, home, 1.1),
            (30., 20.),
        );
        // Taken hold of at its top left corner, the lifted copy reaches further right and down.
        near(
            settle_offset(point(px(100.), px(40.)), point(px(0.), px(0.)), home, 1.1),
            (4., 2.8),
        );
        // Not lifted (a row, a tab): the copy's corner is where the item's was taken.
        near(
            settle_offset(point(px(110.), px(50.)), point(px(10.), px(10.)), home, 1.),
            (0., 0.),
        );
    }

    /// Menus open faster than any other surface, and only fade: no offset, so they appear exactly
    /// where they are drawn. Reduced motion draws them as they are.
    #[test]
    fn menus_fade_in_place_quickly() {
        assert!(MENU < EXIT && MENU <= Duration::from_millis(100));
        force_for_test(true);
        let mut el = fade_in(div(), 0.25);
        let style = el.style();
        assert!(style.opacity.is_some_and(|o| (o - 0.25).abs() < 1e-6));
        assert!(style.inset.left.is_none() && style.inset.top.is_none());
        force_for_test(false);
        assert!(fade_in(div(), 0.25).style().opacity.is_none());
    }

    #[test]
    fn a_retargeted_slide_continues_from_where_it_is() {
        assert!((remaining(Duration::ZERO) - 1.).abs() < 1e-6);
        assert!(remaining(BASE).abs() < 1e-6);
        assert!(remaining(BASE * 2).abs() < 1e-6);
        let start = Instant::now();
        let slide = Slide {
            from: 30.,
            started: start,
        };
        let mid = slide.left(start + BASE / 4);
        assert!(mid > 0. && mid < 30., "partway: {mid}");
        let grid = Slide {
            from: (10., -20.),
            started: start,
        };
        let (x, y) = grid.left(start + BASE);
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6);
    }

    #[test]
    fn cues_play_only_right_after_they_fire() {
        force_for_test(true);
        let mut cue = Cue::default();
        let now = Instant::now();
        assert!(!cue.live_at(now), "nothing fired yet");
        cue.fire();
        assert!(cue.live_at(Instant::now()));
        assert!(
            !cue.live_at(Instant::now() + BASE * 2),
            "over once it has played"
        );
        force_for_test(false);
        let mut off = Cue::default();
        off.fire();
        assert!(!off.live_at(Instant::now()), "reduced motion never plays");
        assert!(off.progress_at(Instant::now()).is_none());
    }

    /// A cue styled in place runs from 0 to 1 over `BASE`, then stops asking for frames.
    #[test]
    fn a_cue_in_place_progresses_over_base() {
        force_for_test(true);
        let mut cue = Cue::default();
        let now = Instant::now();
        assert!(cue.progress_at(now).is_none(), "nothing fired yet");
        cue.fire();
        let at = cue.at.expect("fired");
        assert!(cue.progress_at(at).is_some_and(|t| t.abs() < 1e-6));
        assert!(
            cue.progress_at(at + BASE / 2)
                .is_some_and(|t| (t - 0.5).abs() < 1e-3)
        );
        assert!(cue.progress_at(at + BASE).is_none(), "over");
        force_for_test(false);
    }
}
