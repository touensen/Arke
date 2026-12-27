// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Drop it here for now": what a drag of files is told of the shelf, once the pointer has rested
//! as long as a folder takes to open under one ([`SPRING_DELAY`]). It stays for the rest of that
//! drag. Told a few times, or once the shelf was used, it never comes again
//! ([`SessionState::shelf_hints`]).
//!
//! The pointer is followed by the watch that runs only while files are dragged
//! (`drag_watch.rs`), so there is nothing to do without a drag.
//!
//! [`SessionState::shelf_hints`]: crate::session_state::SessionState::shelf_hints

use gpui::{AnyElement, App, EntityId, Global, Pixels, Point, Task, Window, div, prelude::*};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::Sidebar;
use crate::explorer::PendingDragOut;
use crate::session_state::SHELF_HINTS_MAX;
use crate::settings::SettingsStore;
use crate::shelf::ShelfStore;
use crate::spring::SPRING_DELAY;

/// Where the pointer of the drag in progress rests, and whether the hint shows for it.
struct DragRest {
    at: Point<Pixels>,
    /// The window the hint shows in, once it does.
    shown: Option<EntityId>,
    /// Shows it when the pointer has rested long enough.
    _wait: Task<()>,
}

// Not observed: the window is refreshed as the hint comes, and a drag that ends redraws it.
impl Global for DragRest {}

/// Whether the hint is still to be told: the shelf holds nothing, and it was told less than
/// [`SHELF_HINTS_MAX`] times.
fn wanted(cx: &App) -> bool {
    ShelfStore::global_ref(cx).is_none_or(|store| store.shelf().is_empty())
        && SettingsStore::try_global(cx)
            .is_some_and(|store| store.read(cx).state.get().shelf_hints < SHELF_HINTS_MAX)
}

/// Whether what is dragged could go on the shelf: files, and not ones from it or from the
/// Recycle Bin.
fn drags_files(cx: &App) -> bool {
    cx.has_active_drag()
        && cx
            .try_global::<PendingDragOut>()
            .is_some_and(|drag| !drag.shelf && drag.recycled.is_none())
}

/// The pointer of a drag is at `at` in `window`: the wait for the hint starts again, unless it
/// has hardly moved.
pub(super) fn drag_moved(at: Point<Pixels>, window: &Window, cx: &mut App) {
    let rests = cx
        .try_global::<DragRest>()
        .is_some_and(|rest| rest.shown.is_some() || !crate::spring::moved_on(rest.at, at));
    if rests || !drags_files(cx) || !wanted(cx) {
        return;
    }
    let handle = window.window_handle();
    let wait = cx.spawn(async move |cx| {
        cx.background_executor().timer(SPRING_DELAY).await;
        let _ = cx.update_window(handle, |_, window, cx| show(window, cx));
    });
    cx.set_global(DragRest {
        at,
        shown: None,
        _wait: wait,
    });
}

/// The pointer has rested: the hint shows, and that counts.
fn show(window: &mut Window, cx: &mut App) {
    let Some(Some(workspace)) = window.root::<Workspace>() else {
        return;
    };
    if !cx.has_global::<DragRest>() || !drags_files(cx) || !wanted(cx) {
        return;
    }
    cx.global_mut::<DragRest>().shown = Some(workspace.entity_id());
    if let Some(store) = SettingsStore::try_global(cx) {
        store.read(cx).state.change(|state| state.shelf_hints += 1);
    }
    window.refresh();
}

/// No drag runs any more.
pub(super) fn drag_ended(cx: &mut App) {
    if cx.has_global::<DragRest>() {
        cx.remove_global::<DragRest>();
    }
}

impl Sidebar {
    /// The hint, while a drag is told of the shelf in this window. The caller places it by the
    /// shelf's button.
    pub(super) fn shelf_drag_hint(&self, cx: &App) -> Option<AnyElement> {
        let shown = cx.try_global::<DragRest>()?.shown?;
        if shown != self.workspace.entity_id() || !cx.has_active_drag() {
            return None;
        }
        let text = t!("shelf.drag_hint").into_owned();
        Some(
            div()
                .debug_selector(|| "shelf-drag-hint".to_owned())
                .child(super::tooltips::tooltip_text(&text.into()))
                .into_any_element(),
        )
    }
}
