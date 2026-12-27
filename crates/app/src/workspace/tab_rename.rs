// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Naming a pinned tab in place, on the strip or in the vertical list. The name is Arke's own: it
//! is shown instead of the folder's name, saved with the pin (`SessionTab::name`) and gone when the
//! tab is unpinned. Typing nothing, or the folder's own name, brings the folder's name back.

use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};

use super::Workspace;
use crate::text_input::{InputEvent, TextInput};

/// The pinned tab being renamed and the box it is typed in.
pub(super) struct TabRename {
    /// The tab's identity (its place can change while the box is open).
    pub(super) id: u64,
    pub(super) input: Entity<TextInput>,
    /// The folder's name; typing it (or nothing) brings it back.
    default: String,
    _subscriptions: [Subscription; 2],
}

impl Workspace {
    /// Starts renaming tab `ix` if it is a pinned tab showing one folder; any other tab is left
    /// alone.
    pub(super) fn start_tab_rename(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(ix).filter(|t| t.pinned && !t.is_split()) else {
            return;
        };
        if self.page_title(tab.view().entity_id()).is_some() {
            return;
        }
        // The box is drawn on the strip or in the full sidebar, so one of them has to show.
        if !Self::horizontal_tabs(cx) && self.sidebar_is_rail() {
            return;
        }
        let id = tab.id;
        let default = tab.view().read(cx).tab_title().to_string();
        let text = tab.name.clone().unwrap_or_else(|| default.clone());
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text(text, cx);
            input.select_all_text(cx);
            input
        });
        let focus = input.read(cx).focus_handle(cx);
        let subscriptions =
            [
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Confirm => this.commit_tab_rename(window, cx),
                        InputEvent::Cancel => this.cancel_tab_rename(window, cx),
                        InputEvent::Changed => {}
                    }
                }),
                // Clicking elsewhere keeps what was typed, like renaming a file.
                cx.on_blur(&focus, window, |this, window, cx| {
                    this.commit_tab_rename(window, cx);
                }),
            ];
        self.sidebar.update(cx, |s, _| {
            s.tab_rename = Some(TabRename {
                id,
                input,
                default,
                _subscriptions: subscriptions,
            });
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_tab_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.sidebar.update(cx, |s, _| s.tab_rename.take()) else {
            return;
        };
        let typed = rename.input.read(cx).committed_text().trim().to_owned();
        let name = (!typed.is_empty() && typed != rename.default).then_some(typed);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == rename.id && t.pinned) {
            tab.name = name;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn cancel_tab_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .sidebar
            .update(cx, |s, _| s.tab_rename.take().is_some())
        {
            self.focus_active(window, cx);
            cx.notify();
        }
    }
}
