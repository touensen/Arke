// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drags across the window: handing the files to Windows drag and drop as they leave it, ending a
//! drag on any release, and tidying up after one.

use std::sync::Arc;

use gpui::{AnyElement, App, Context, MouseButton, Window, prelude::*, px};

use super::{Workspace, pindrop};
use crate::explorer::Explorer;

impl Workspace {
    /// When dragged files leave the window, hand off from Arke's drag to Windows drag and drop so they can
    /// land in browsers, mail, the desktop and so on. Mouse moves are only tracked while a drag is active.
    pub(super) fn render_drag_out_watch(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::explorer::PendingDragOut;
        if !cx.has_active_drag() {
            if cx.has_global::<PendingDragOut>() {
                cx.remove_global::<PendingDragOut>();
            }
            return None;
        }
        if !cx.has_global::<PendingDragOut>() {
            return None;
        }
        let shell = Arc::clone(&self.services.shell);
        Some(
            gpui::canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let shell = Arc::clone(&shell);
                    let moved = Arc::clone(&shell);
                    window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, cx| {
                        if phase != gpui::DispatchPhase::Bubble
                            || e.pressed_button.is_none_or(|b| !drags(b, cx))
                        {
                            return;
                        }
                        let size = window.viewport_size();
                        // Over another program's window on top of Arke (a launcher toolbar, an
                        // always-on-top window) counts as outside: the drop is for it (#128).
                        // Not asked for a finger: the mouse pointer is where the mouse left it,
                        // not under the finger, until the drag loop moves it there (#1621).
                        let in_view = e.position.x >= px(0.)
                            && e.position.y >= px(0.)
                            && e.position.x < size.width
                            && e.position.y < size.height;
                        let inside = in_view
                            && (cx.has_global::<crate::touch_hold::TouchPress>()
                                || !moved.covered_at_cursor(Explorer::owner_from(window)));
                        if inside {
                            super::shelf_hint::drag_moved(e.position, window, cx);
                        } else {
                            if cx.has_global::<crate::explorer::PendingDragOut>() {
                                log::info!(
                                    "drag out: handing over at {:?} ({})",
                                    e.position,
                                    if in_view {
                                        "covered"
                                    } else {
                                        "left the window"
                                    }
                                );
                            }
                            hand_drag_to_windows(&moved, window, cx, false);
                        }
                    });
                    // Another program took the mouse in the middle of the drag (Alt+Tab, #326):
                    // the window is told the press is over (`handle_capture_changed_msg` in our
                    // GPUI patch), though the button may still be down. Windows' drag goes on
                    // across the switch, as File Explorer's does; Arke's own can't (GPUI ends it
                    // on this release), so there is nothing to come back to. Arke, now in the
                    // background, can't read the button (`GetAsyncKeyState` says up), so Windows'
                    // drag drops only once it has seen the button down itself.
                    window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, window, cx| {
                        let lost = e.click_count == 0 && e.position.x < px(-50_000.);
                        if phase == gpui::DispatchPhase::Capture
                            && lost
                            && drags(e.button, cx)
                            && cx.has_global::<crate::explorer::PendingDragOut>()
                            && !cx.has_global::<crate::touch_hold::TouchPress>()
                        {
                            // Esc with Ctrl held is Start's key, so it comes as this: the drag is
                            // cancelled, as Esc alone does.
                            if shell.escape_pressed() {
                                crate::explorer::stop_drag(window, cx);
                                window.refresh();
                                return;
                            }
                            log::info!(
                                "press lost mid-drag: the files go to Windows drag and drop"
                            );
                            hand_drag_to_windows(&shell, window, cx, true);
                        }
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }

    /// While a drag runs, any release ends it whatever the drop did, and clears what the drag's
    /// card and the sidebar's marks were showing. A target that turns the drop down (a folder
    /// dropped on itself) still has GPUI take the drag, but without a redraw: the card stayed on
    /// screen (#578). Once the release has been handled, the window is drawn again.
    pub(super) fn render_drag_end_watch(cx: &App) -> Option<AnyElement> {
        if !cx.has_active_drag() {
            return None;
        }
        Some(
            gpui::canvas(
                |_, _, _| (),
                |_, (), window, _| {
                    window.on_mouse_event(|_: &gpui::MouseUpEvent, phase, window, cx| {
                        if phase != gpui::DispatchPhase::Capture {
                            return;
                        }
                        window.defer(cx, |window, cx| {
                            if !cx.has_active_drag() {
                                crate::explorer::clear_drop_hover(cx);
                                pindrop::clear(cx);
                                // A right drag let go where nothing took it, after its tab was
                                // left for another (whose list doesn't end it): the next left
                                // drag must not ask.
                                if cx.has_global::<crate::explorer::RightDrag>() {
                                    cx.remove_global::<crate::explorer::RightDrag>();
                                }
                                window.refresh();
                            }
                        });
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }

    /// Cleanup after a drag: clears drag state and undoes what spring-loaded places did if nothing
    /// was dropped.
    pub(super) fn after_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::spring::needs_settle(cx) {
            window.defer(cx, crate::spring::settle);
        }
        if crate::explorer::list_drag_ended(cx) {
            cx.defer(crate::explorer::end_list_drag);
        }
        if !cx.has_active_drag() {
            // A favorite drag that ended with no drop (Esc, or the window losing the mouse): the
            // favorites go back the way they were.
            if self.sidebar.read(cx).favorite_drag.pin_dragging {
                self.restore_pins(cx);
            }
            self.sidebar
                .update(cx, |s, _| s.favorite_drag.pin_dragging = false);
            self.tab_drag.tab = None;
            self.tab_drag.tabs_origin = None;
            self.close_tab_ghost(cx);
            self.sidebar.update(cx, |s, _| s.favorite_drag.end_tile());
            pindrop::clear(cx);
            super::shelf_hint::drag_ended(cx);
            crate::explorer::forget_shortcuts(cx);
        }
    }

    /// Esc during a drag: every live reorder goes back to how it was when the drag started (the
    /// tabs, Home's favorite cards, the menu's rows, the layout editor's pieces; the favorites go
    /// back as the drag ends without a drop).
    pub(super) fn cancel_reorders(&mut self, cx: &mut Context<Self>) {
        self.restore_tabs_origin(cx);
        self.cancel_home_card_drags(cx);
        self.cancel_layout_drag(cx);
    }
}

/// Whether `button` is the one holding the current drag: the left button, or the right one for a
/// right drag, which goes on into the program it is let go on: there File Explorer's own menu asks
/// what to do, as Arke's does inside (#667).
fn drags(button: MouseButton, cx: &App) -> bool {
    button == MouseButton::Left
        || (button == MouseButton::Right && cx.has_global::<crate::explorer::RightDrag>())
}

/// Hands the files of the current drag to Windows drag and drop, once (the drag-out data is taken):
/// the cursor left the window, or another program took the mouse mid-drag (`after_lost_press`).
fn hand_drag_to_windows(
    shell: &Arc<dyn crate::shell::Shell>,
    window: &mut Window,
    cx: &mut App,
    after_lost_press: bool,
) {
    use crate::explorer::PendingDragOut;
    if !cx.has_global::<PendingDragOut>() {
        return;
    }
    // Recycle Bin items go as the shell's own, whose IDs are read in the background as the drag
    // starts: until they are there Arke's drag goes on, and tries again on the next move.
    if cx
        .global::<PendingDragOut>()
        .recycled
        .as_ref()
        .is_some_and(|recycled| recycled.ids.is_none())
    {
        return;
    }
    let pending = cx.remove_global::<PendingDragOut>();
    // Items of an archive whose password isn't known: said once, and the drag stays in Arke.
    if let Some(path) = pending.locked.clone() {
        window.defer(cx, move |window, cx| {
            if let Some(Some(workspace)) = window.root::<Workspace>() {
                let pane = workspace.read(cx).active_view().clone();
                pane.update(cx, |pane, cx| pane.want_password(path, cx));
            }
        });
        return;
    }
    // The page lists the bin again once the drag is over: what was let go on a folder is gone.
    let bin_page = pending.recycled.as_ref().map(|r| r.page.clone());
    // What the program it ends in may do with the files: the drop policy's answer for a drag
    // leaving the window, with the keys held as it leaves.
    let offers = pending
        .offers(window.modifiers())
        .map_or(crate::shell::DragOffers::ALL, |a| {
            crate::shell::DragOffers {
                copy: a.copy,
                moves: a.moves,
                links: a.links,
            }
        });
    // Keep Arke's drag alive (just hidden) so it can resume if the cursor comes back.
    cx.set_global(crate::explorer::DraggingOutside);
    window.refresh();
    let shell = Arc::clone(shell);
    let handle = window.window_handle();
    // Enter the Windows drag loop only after this mouse event is handled, outside GPUI's event
    // dispatch.
    cx.spawn(async move |cx| {
        let end = match (&pending.recycled, &pending.remote) {
            (Some(recycled), _) => match &recycled.ids {
                Some(ids) => shell.drag_out_recycled(ids, pending.image.as_ref(), after_lost_press),
                None => Ok(crate::shell::DragOutEnd::Finished),
            },
            (None, Some(items)) => {
                let (copies, told) = flume::unbounded();
                let subject = items
                    .sources
                    .first()
                    .and_then(|path| path.file_name())
                    .map(|name| (name.to_string_lossy().into_owned(), items.sources.len()));
                let _ = cx.update_window(handle, |root, _, cx| {
                    if let Ok(workspace) = root.downcast::<Workspace>() {
                        let pane = workspace.read(cx).active_view().clone();
                        pane.update(cx, |_, cx| Explorer::follow_drop_copies(subject, told, cx));
                    }
                });
                shell.drag_out_remote(items, pending.image.as_ref(), after_lost_press, &copies)
            }
            (None, None) => {
                // Where the system's drag runs in the window's own event loop (Linux), it is
                // started here and ends later; elsewhere `drag_out` runs it to its end.
                let started = cx
                    .update_window(handle, |_, window, cx| {
                        shell.start_drag_out(&pending.paths, offers, after_lost_press, window, cx)
                    })
                    .ok()
                    .flatten();
                match started {
                    Some(end) => Ok(end
                        .recv_async()
                        .await
                        .unwrap_or(crate::shell::DragOutEnd::Finished)),
                    None => shell.drag_out(
                        &pending.paths,
                        offers,
                        pending.image.as_ref(),
                        after_lost_press,
                    ),
                }
            }
        };
        if let Err(err) = &end {
            log::warn!("drag out to another program failed: {err}");
        }
        let _ = cx.update_window(handle, |_, window, cx| {
            if let Some(page) = &bin_page {
                let _ = page.update(cx, super::super::recycle_bin::RecycleBin::refresh);
            }
            if cx.has_global::<crate::explorer::DraggingOutside>() {
                cx.remove_global::<crate::explorer::DraggingOutside>();
            }
            if matches!(end, Ok(crate::shell::DragOutEnd::Returned)) && cx.has_active_drag() {
                // Dragged back in: Arke's drag continues, and leaving again hands off to Windows
                // again.
                cx.set_global(pending);
            } else {
                crate::explorer::stop_drag(window, cx);
                // The finger that held the drag was lifted in Windows' drag loop, which GPUI's
                // touch handling doesn't hear of: the next drag is not a finger's (#1621).
                crate::touch_hold::end_touch_press(cx);
            }
            window.refresh();
        });
    })
    .detach();
}
