// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Spring-loaded places: holding a drag over some places acts after a pause, like Explorer and
//! Finder. Which places do and what they do is the drop policy's to say
//! (`explorer/drop_policy.rs`, which `explorer/dnd.rs` asks); this module runs the countdown.
//!
//! - Over a place, a thin bar fills over [`SPRING_DELAY`] and then it acts; moving away before it
//!   fills cancels, so a brush-past doesn't jump in. The same for drags from Arke and from
//!   another program.
//! - A folder opens in the tab, a sidebar tree row expands, a background tab comes forward, the
//!   Back button goes back, the path bar's "..." lists its levels.
//! - If the drag ends without a drop (Esc, a place that takes nothing, another app), all of that
//!   is undone: the tab returns to the folder where the drag started, expanded rows close, and
//!   the tab that was in front comes back. After a drop it stays.

use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Entity, Global, WeakEntity, Window, div, prelude::*,
    relative,
};

use crate::explorer::Explorer;
use crate::theme;
use crate::workspace::Workspace;

pub(crate) use crate::explorer::drop_policy::SPRING_DELAY;

/// What to do when the timer fires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Open(PathBuf),
    /// Expands the sidebar's tree row of this folder (`true`: the one under a favorite).
    Expand(PathBuf, bool),
    /// Brings the tab with this id forward.
    Activate(u64),
    Back,
    /// List these levels (the path bar's collapsed "...") in a menu whose rows take the drop.
    /// Opens no folder, so it also works on a pinned tab.
    Levels(Vec<(String, PathBuf)>),
}

impl Action {
    /// Whether it changes the tab's folder.
    const fn navigates(&self) -> bool {
        matches!(self, Self::Open(_) | Self::Back)
    }
}

/// Which tab acts: the list itself (path bar, Back in the list top bar), the window's current tab
/// (sidebar), or a tab of the window's (the tabs).
#[derive(Clone)]
pub(crate) enum Target {
    Explorer(WeakEntity<Explorer>),
    Workspace(WeakEntity<Workspace>),
    Tab {
        workspace: WeakEntity<Workspace>,
        view: WeakEntity<Explorer>,
    },
}

impl Target {
    /// The tab's list.
    pub(crate) fn view(&self, cx: &App) -> Option<Entity<Explorer>> {
        match self {
            Self::Explorer(e) => e.upgrade(),
            Self::Workspace(w) => w.upgrade().map(|w| w.read(cx).active_view().clone()),
            Self::Tab { view, .. } => view.upgrade(),
        }
    }

    /// The list in front where this target is: its own when it is a list's, else its window's
    /// active tab, which a tab not yet brought forward is behind. A drop menu opens there, where
    /// it is seen (#667).
    pub(crate) fn shown(&self, cx: &App) -> Option<Entity<Explorer>> {
        match self {
            Self::Explorer(e) => e.upgrade(),
            Self::Workspace(w) | Self::Tab { workspace: w, .. } => {
                w.upgrade().map(|w| w.read(cx).active_view().clone())
            }
        }
    }

    fn workspace(&self) -> Option<Entity<Workspace>> {
        match self {
            Self::Explorer(_) => None,
            Self::Workspace(w) | Self::Tab { workspace: w, .. } => w.upgrade(),
        }
    }
}

struct Pending {
    key: String,
    since: Instant,
}

/// App-wide (only one drag at a time).
#[derive(Default)]
struct SpringState {
    pending: Option<Pending>,
    /// Where this drag was before its first auto-open; returned to if there's no drop
    origin: Option<(WeakEntity<Explorer>, PathBuf)>,
    /// Tree rows this drag expanded; closed again if there's no drop.
    expanded: Vec<(WeakEntity<Workspace>, PathBuf, bool)>,
    /// The tab that was in front before this drag brought another forward; in front again if
    /// there's no drop.
    front: Option<(WeakEntity<Workspace>, u64)>,
    /// This drag was dropped (no need to go back)
    dropped: bool,
    /// Cursor position at the last auto-open. The path bar relayouts after opening and a different
    /// target lands under the cursor, so the next countdown waits for real movement or levels would
    /// open in a chain.
    cooldown: Option<gpui::Point<gpui::Pixels>>,
}

impl SpringState {
    fn left_something(&self) -> bool {
        self.pending.is_some()
            || self.origin.is_some()
            || !self.expanded.is_empty()
            || self.front.is_some()
            || self.dropped
    }
}

/// Cursor movement needed after an auto-open before a new countdown starts
const MOVE_TO_REARM: f32 = 8.;

/// Whether the pointer went on from `from` to `to`, more than a hand holding it still moves it.
pub(crate) fn moved_on(from: gpui::Point<gpui::Pixels>, to: gpui::Point<gpui::Pixels>) -> bool {
    let moved = (to.x - from.x).abs().max((to.y - from.y).abs());
    moved >= gpui::px(MOVE_TO_REARM)
}

// Not observed: a change that shows (a countdown starting or stopping, a folder opened) refreshes
// the window here, and the rest happens during a drag, when GPUI refreshes the window on every
// mouse move.
impl Global for SpringState {}

/// Called by places while a drag passes over (`on_drag_move`), with the pointer at `position`,
/// `inside` the place or not: start the countdown on enter, cancel on leave. `key` identifies the
/// place (the same folder in the path bar and sidebar are two places).
pub(crate) fn hover_at(
    key: String,
    action: Action,
    target: Target,
    inside: bool,
    position: gpui::Point<gpui::Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    // A pinned tab keeps its folder, and a drag shouldn't open tabs on the way: no countdown
    // over its targets (it used to run to the end and then do nothing).
    if inside && action.navigates() && target.view(cx).is_some_and(|v| v.read(cx).keeps_folder()) {
        return;
    }
    let state = cx.default_global::<SpringState>();
    if let Some(at) = state.cooldown {
        if !moved_on(at, position) {
            return;
        }
        state.cooldown = None;
    }
    let current = state.pending.as_ref().map(|p| p.key.as_str());
    if inside && current != Some(key.as_str()) {
        let since = Instant::now();
        state.pending = Some(Pending {
            key: key.clone(),
            since,
        });
        window.refresh();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(SPRING_DELAY).await;
                let _ = cx.update(|window, cx| fire(&key, since, &action, &target, window, cx));
            })
            .detach();
    } else if !inside && current == Some(key.as_str()) {
        state.pending = None;
        window.refresh();
    }
}

/// The place `key` doesn't spring for the drag over it now (it would add to the favorites, say):
/// its countdown, if one runs, stops.
pub(crate) fn leave(key: &str, window: &mut Window, cx: &mut App) {
    let running = cx
        .try_global::<SpringState>()
        .and_then(|s| s.pending.as_ref())
        .is_some_and(|p| p.key == key);
    if running {
        cx.global_mut::<SpringState>().pending = None;
        window.refresh();
    }
}

/// Timer fired: if still on the same target and still dragging, act.
fn fire(
    key: &str,
    since: Instant,
    action: &Action,
    target: &Target,
    window: &mut Window,
    cx: &mut App,
) {
    let still = cx
        .try_global::<SpringState>()
        .and_then(|s| s.pending.as_ref())
        .is_some_and(|p| p.key == key && p.since == since);
    if !still || !cx.has_active_drag() {
        return;
    }
    {
        let state = cx.global_mut::<SpringState>();
        state.pending = None;
        state.cooldown = Some(window.mouse_position());
    }
    match action {
        Action::Expand(path, favorite) => {
            if let Some(ws) = target.workspace() {
                let expanded = ws.update(cx, |ws, cx| ws.spring_expand(path, *favorite, cx));
                if expanded {
                    cx.global_mut::<SpringState>().expanded.push((
                        ws.downgrade(),
                        path.clone(),
                        *favorite,
                    ));
                }
            }
        }
        Action::Activate(id) => {
            if let Some(ws) = target.workspace() {
                let was = ws.update(cx, |ws, cx| ws.spring_activate(*id, window, cx));
                let state = cx.global_mut::<SpringState>();
                if state.front.is_none()
                    && let Some(was) = was
                {
                    state.front = Some((ws.downgrade(), was));
                }
            }
        }
        Action::Open(_) | Action::Back | Action::Levels(_) => {
            let Some(view) = target.view(cx) else {
                return;
            };
            // A pinned tab keeps its folder, and a drag shouldn't open tabs on the way: no spring
            // there.
            if action.navigates() && view.read(cx).keeps_folder() {
                return;
            }
            let here = view
                .read(cx)
                .display_path()
                .map(std::path::Path::to_path_buf);
            let state = cx.global_mut::<SpringState>();
            if state.origin.is_none()
                && action.navigates()
                && let Some(here) = here
            {
                state.origin = Some((view.downgrade(), here));
            }
            view.update(cx, |e, cx| match action {
                Action::Open(path) => e.navigate(path.clone(), arke_core::NavKind::New, cx),
                Action::Back => e.go_back(&crate::explorer::GoBack, window, cx),
                Action::Levels(levels) => e.open_levels_for_drag(levels.clone(), window, cx),
                Action::Expand(..) | Action::Activate(_) => {}
            });
        }
    }
    window.refresh();
}

/// The target whose countdown is running, if any.
#[cfg(test)]
pub(crate) fn pending_key(cx: &App) -> Option<String> {
    cx.try_global::<SpringState>()?
        .pending
        .as_ref()
        .map(|p| p.key.clone())
}

/// A drop happened: what the countdowns did stays when the drag ends.
pub(crate) fn note_drop(cx: &mut App) {
    cx.default_global::<SpringState>().dropped = true;
}

/// Cleanup after a drag ends (checked on every window redraw, run in a defer): without a drop,
/// undoes what the countdowns did.
pub(crate) fn settle(window: &mut Window, cx: &mut App) {
    if cx.has_active_drag()
        || !cx
            .try_global::<SpringState>()
            .is_some_and(SpringState::left_something)
    {
        return;
    }
    let state = std::mem::take(cx.global_mut::<SpringState>());
    // The bar under a counting place is drawn from the state just cleared: redraw, or it stays on
    // screen after the drop until something else repaints.
    if state.pending.is_some() {
        window.refresh();
    }
    if state.dropped {
        return;
    }
    if let Some((view, path)) = state.origin
        && let Some(view) = view.upgrade()
    {
        view.update(cx, |e, cx| e.navigate(path, arke_core::NavKind::New, cx));
    }
    for (ws, path, favorite) in state.expanded.into_iter().rev() {
        if let Some(ws) = ws.upgrade() {
            ws.update(cx, |ws, cx| ws.spring_collapse(&path, favorite, cx));
        }
    }
    if let Some((ws, id)) = state.front
        && let Some(ws) = ws.upgrade()
    {
        ws.update(cx, |ws, cx| {
            ws.spring_activate(id, window, cx);
        });
    }
}

/// Whether cleanup is needed (not dragging, but a countdown or something to undo remains).
pub(crate) fn needs_settle(cx: &App) -> bool {
    !cx.has_active_drag()
        && cx
            .try_global::<SpringState>()
            .is_some_and(SpringState::left_something)
}

/// The filling bar under the target being counted down (place inside the target's `relative()`).
pub(crate) fn bar(key: &str, cx: &App) -> Option<AnyElement> {
    let pending = cx.try_global::<SpringState>()?.pending.as_ref()?;
    if pending.key != key {
        return None;
    }
    let started = pending.since;
    // Progress from the countdown start (continues across redraws instead of restarting).
    let id = format!("spring-{key}-{:?}", started);
    Some(
        div()
            .absolute()
            .left_0()
            .bottom_0()
            .h(gpui::px(2.))
            .rounded(theme::R_FULL)
            .bg(theme::signal())
            .debug_selector(|| "spring-bar".to_owned())
            .with_animation(
                gpui::ElementId::Name(id.into()),
                Animation::new(SPRING_DELAY),
                |el, t| el.w(relative(t)),
            )
            .into_any_element(),
    )
}

/// Wrap the Back button: hovering during a drag counts down and goes back, as the drop policy
/// says. `slot` tells the list top bar button from the sidebar one.
pub(crate) fn back_target(
    slot: &str,
    target: Target,
    can_back: bool,
    button: impl IntoElement,
    cx: &App,
) -> AnyElement {
    use crate::explorer::TakesDrops as _;
    let place = crate::explorer::DropPlace::new(crate::explorer::drop_policy::Target::Back, target)
        .key(format!("back:{slot}"))
        .look(crate::explorer::Look::Not);
    div()
        .relative()
        .flex_none()
        .child(button)
        .children(place.spring_bar(cx))
        .when(can_back, |d| d.drop_target(place))
        .into_any_element()
}
