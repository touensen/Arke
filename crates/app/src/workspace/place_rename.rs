// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Renaming a mapped network drive, network place or saved remote location in place, in the
//! sidebar or on Home. The name is kept in Arke's settings (`place_names.rs`) and nothing in
//! Windows changes.
//!
//! A folder of the sidebar's tree is renamed in the same box, in its row, but it is the folder
//! that gets the name, as by a rename in the file list.

use std::path::{Path, PathBuf};

use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};

use super::Workspace;
use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};

/// The place being renamed and the box it is typed in.
pub(super) struct PlaceRename {
    pub(super) path: PathBuf,
    /// It is a folder of the tree, which is renamed itself.
    pub(super) folder: bool,
    /// The name without a custom one; typing it (or nothing) brings it back.
    default: String,
    pub(super) input: Entity<TextInput>,
    _subscriptions: [Subscription; 2],
}

impl Workspace {
    /// Starts renaming `path` if it is a place that can be (mapped drive, network place, saved
    /// remote location); anything else is left alone.
    pub(super) fn start_place_rename(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = SettingsStore::global(cx).read(cx);
        let settings = &store.settings;
        // The box is drawn in the sidebar or on Home, so one of them has to show.
        if self.sidebar_is_rail() && !self.home_open() {
            return;
        }
        let places = std::sync::Arc::clone(&self.active_view().read(cx).places);
        let shares = store.state.get().net_places.clone();
        let Some(default) = super::sidebar::place_default_name(settings, &shares, &places, path)
        else {
            return;
        };
        let text = settings
            .place_name(path)
            .map_or_else(|| default.clone(), str::to_owned);
        self.open_place_box(path, default, text, false, window, cx);
    }

    /// Starts renaming the folder `path` of the tree, in its row.
    pub(super) fn start_folder_rename(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        // The tree is drawn in the full sidebar, which is open over the content while it is
        // collapsed: it stays until the name is in.
        if self.sidebar_is_rail() {
            self.rename_peek(cx);
        }
        self.open_place_box(path, name.clone(), name, true, window, cx);
    }

    /// Opens the box for `path` (`folder`: [`PlaceRename::folder`]) with `text` in it, selected.
    fn open_place_box(
        &mut self,
        path: &Path,
        default: String,
        text: String,
        folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            if folder {
                input.set_max_len(arke_core::path::NAME_MAX);
            }
            input.set_text(text, cx);
            input.select_all_text(cx);
            input
        });
        let focus = input.read(cx).focus_handle(cx);
        let subscriptions =
            [
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Confirm => this.commit_place_rename(window, cx),
                        InputEvent::Cancel => this.cancel_place_rename(window, cx),
                        InputEvent::Changed => {}
                    }
                }),
                // Clicking elsewhere keeps what was typed, like renaming a file.
                cx.on_blur(&focus, window, |this, window, cx| {
                    this.commit_place_rename(window, cx);
                }),
            ];
        self.sidebar.update(cx, |s, _| {
            s.place_rename = Some(PlaceRename {
                path: path.to_path_buf(),
                folder,
                default,
                input,
                _subscriptions: subscriptions,
            });
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_place_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.sidebar.update(cx, |s, _| s.place_rename.take()) else {
            return;
        };
        if rename.folder {
            self.commit_folder_rename(rename, window, cx);
            return;
        }
        let typed = rename.input.read(cx).committed_text();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.rename_place(&rename.path, &typed, &rename.default),
                cx,
            );
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Renames the folder to what was typed. With a name it can't have the box stays, to put it
    /// right, as in the list, and a notice says why.
    fn commit_folder_rename(
        &mut self,
        rename: PlaceRename,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let typed = rename.input.read(cx).text().to_owned();
        let view = self.active_view().clone();
        let renamed = view.update(cx, |view, cx| {
            let renamed = view.rename_folder(&rename.path, &typed, cx);
            if let Err(problem) = &renamed {
                view.notice.text = Some(problem.to_string());
                cx.notify();
            }
            renamed
        });
        if renamed.is_ok() {
            self.end_rename_peek(cx);
            self.focus_active(window, cx);
        } else {
            window.focus(&rename.input.read(cx).focus_handle(cx), cx);
            self.sidebar
                .update(cx, |s, _| s.place_rename = Some(rename));
        }
        cx.notify();
    }

    fn cancel_place_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .sidebar
            .update(cx, |s, _| s.place_rename.take().is_some())
        {
            self.end_rename_peek(cx);
            self.focus_active(window, cx);
            cx.notify();
        }
    }
}
