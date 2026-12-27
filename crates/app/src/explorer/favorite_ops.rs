// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Adding a folder or file to the favorites and taking it off them, wherever in the window that is
//! asked: what it says, and Undo, are on the pane's notice.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Context};
use rust_i18n::t;

use super::{Explorer, NoticeAction};
use crate::settings::{PinPlace, Settings, SettingsStore};

impl Explorer {
    /// "Add to favorites" or "Remove from favorites" in the menu of `targets`, or of the folder
    /// shown. A single file is a favorite of its own (#348); several items are their first folder.
    pub(super) fn toggle_favorite(&mut self, targets: &[(PathBuf, bool)], cx: &mut Context<Self>) {
        let (path, is_file) = match targets {
            [] => match self.current_path() {
                Some(folder) => (folder.to_path_buf(), false),
                None => return,
            },
            [(file, false)] => (file.clone(), true),
            [(folder, true), ..] => (folder.clone(), false),
            _ => return,
        };
        if self.remove_favorite(&path, cx) {
            return;
        }
        let places = Arc::clone(&self.places);
        let mut went = PinPlace::Already;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    went = if is_file {
                        st.pin_file(&path)
                    } else {
                        st.pin(&path, &places)
                    };
                },
                cx,
            );
        });
        if went == PinPlace::List {
            self.notice.text = Some(t!("sidebar.pinned_to_list").into_owned());
        }
        if matches!(went, PinPlace::List | PinPlace::AsList) {
            crate::workspace::flash_pin(path);
        }
        cx.notify();
    }

    /// Takes `path` off the favorites (tiles or list) and offers Undo on a toast for a while: from
    /// a menu, or dragged off the sidebar. `false` when it isn't one.
    pub(crate) fn remove_favorite(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        let places = Arc::clone(&self.places);
        let mut removed = None;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| removed = st.take_favorite(path, &places), cx);
        });
        let Some(removed) = removed else {
            return false;
        };
        let text = t!("sidebar.favorite_removed").into_owned();
        self.offer_settings_undo(text, move |st| st.put_back_favorite(&removed, &places), cx);
        true
    }

    /// Takes the group of favorites called `name` apart (#1272): its favorites stay, in none. With
    /// Undo on the toast, as for a favorite removed.
    pub(crate) fn remove_favorite_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let mut removed = None;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| removed = st.remove_favorite_group(name), cx);
        });
        if let Some(removed) = removed {
            let text = t!("sidebar.group_removed", name = name).into_owned();
            let undo = move |st: &mut Settings| st.put_back_favorite_group(&removed);
            self.offer_settings_undo(text, undo, cx);
        }
    }

    /// Says `text` on a toast with Undo, which does `undo` to the settings.
    fn offer_settings_undo(
        &mut self,
        text: String,
        undo: impl Fn(&mut Settings) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.notice.text = Some(text.clone());
        self.notice.actions = vec![NoticeAction {
            text,
            label: t!("toast.undo").into_owned().into(),
            run: Rc::new(move |cx: &mut App| {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(&undo, cx);
                });
            }),
        }];
        cx.notify();
    }
}
