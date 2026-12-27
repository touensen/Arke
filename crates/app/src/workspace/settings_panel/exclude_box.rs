// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Search › Drives: the box that finds a folder to leave out of the whole-PC search.
//!
//! The index knows every folder by name, so part of the name is enough: no file dialog, no path
//! to know. A full path works too, also where the index doesn't reach (it isn't built yet). Each
//! folder found has a button that leaves it out; Enter takes the first. It then joins the
//! excluded ones below and the box is empty for the next.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::index_service::IndexSet;
use gpui::{
    AnyElement, App, Context, Entity, Focusable as _, Subscription, Task, Window, div, prelude::*,
};
use rust_i18n::t;

use super::SettingsPanel;
use super::rows::{card, command_field, set};
use crate::assets::Icon;
use crate::settings::{Settings, SettingsStore};
use crate::text_input::{InputEvent, TextInput};

/// Most folders listed.
const MAX_FOUND: usize = 6;
/// Asked of the index, as some of them are left out already.
const ASKED: usize = 60;

pub(super) struct ExcludeBox {
    pub(super) input: Entity<TextInput>,
    /// The folders found for what is typed, best first; `None` before an answer.
    found: Option<Vec<PathBuf>>,
    /// The lookup under way; typing on replaces it.
    lookup: Option<Task<()>>,
    _events: Subscription,
}

impl ExcludeBox {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsPanel>) -> Self {
        let hint = t!("settings.search_exclude_hint").into_owned();
        let input = cx.new(|cx| TextInput::new(hint, cx).key_stop());
        let events = cx.subscribe_in(&input, window, SettingsPanel::on_exclude_input);
        Self {
            input,
            found: None,
            lookup: None,
            _events: events,
        }
    }

    /// The folders to list under the box.
    pub(super) fn found(&self) -> &[PathBuf] {
        self.found.as_deref().unwrap_or_default()
    }

    /// The box in its row, which says so when nothing was found.
    pub(super) fn row(&self, window: &Window, cx: &App) -> AnyElement {
        let nothing = self.found.as_ref().is_some_and(Vec::is_empty);
        let focused = self.input.focus_handle(cx).is_focused(window);
        card(
            Icon::Folder,
            t!("settings.search_exclude"),
            nothing.then(|| t!("settings.search_exclude_none")),
            div()
                .debug_selector(|| "exclude-folder".to_owned())
                .child(command_field((&self.input, focused)))
                .into_any_element(),
        )
    }
}

/// Leaves `folder` out of the whole-PC search.
pub(super) fn exclude(st: &mut Settings, folder: &Path) {
    let same = |p: &PathBuf| arke_core::path::same(p, folder);
    if !st.search_excluded.iter().any(same) {
        st.search_excluded.push(folder.to_path_buf());
    }
}

/// What `typed` finds: the folder at that path if it is a full one, else folders by name from the
/// index. Only what can be left out: not a drive (it has its switch), not on the network, not
/// left out already. Background thread.
fn find(
    typed: &str,
    fs: &dyn arke_core::Fs,
    index: Option<&IndexSet>,
    settings: &Settings,
) -> Vec<PathBuf> {
    let path = Path::new(typed);
    let found = if path.is_absolute() {
        let folder = !crate::global_search::is_network_path(path)
            && fs.stat(path).is_ok_and(|entry| entry.is_dir_like());
        folder.then(|| path.to_path_buf()).into_iter().collect()
    } else {
        let query = format!("folder: {typed}");
        let clock = crate::platform::sys::clock();
        let hits = index.map_or_default(|index| index.search(&query, clock, ASKED, true));
        hits.into_iter()
            .filter(|hit| hit.is_dir)
            .map(|hit| hit.path)
            .collect::<Vec<_>>()
    };
    found
        .into_iter()
        .filter(|folder| folder.parent().is_some())
        .filter(|folder| crate::global_search::local_search_state(settings, folder) == Some(true))
        .take(MAX_FOUND)
        .collect()
}

impl SettingsPanel {
    fn on_exclude_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => self.find_to_exclude(cx),
            // Not while the list is still the one for what was typed before.
            InputEvent::Confirm => {
                if self.exclude_box.lookup.is_none()
                    && let Some(folder) = self.exclude_box.found().first().cloned()
                {
                    set(cx, move |st| exclude(st, &folder));
                }
            }
            InputEvent::Cancel => {
                self.clear_exclude_box(cx);
                window.focus(&self.focus, cx);
            }
        }
    }

    fn find_to_exclude(&mut self, cx: &mut Context<Self>) {
        let typed = self.exclude_box.input.read(cx).committed_text();
        let typed = typed.trim().trim_matches('"').trim().to_owned();
        if typed.is_empty() {
            self.exclude_box.found = None;
            self.exclude_box.lookup = None;
            cx.notify();
            return;
        }
        let fs = Arc::clone(&self.fs);
        let shell = Arc::clone(&self.shell);
        let index = crate::global_search::GlobalSearch::local_service(cx);
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("find-to-exclude", move || {
            let typed = shell.expand_env(&typed);
            // Ignored: more was typed, and nobody waits for this answer.
            let _ = tx.send(find(&typed, fs.as_ref(), index.as_deref(), &settings));
        });
        self.exclude_box.lookup = Some(cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.exclude_box.found = Some(found);
                // This task is finished: let go of it without cancelling it from inside.
                if let Some(done) = this.exclude_box.lookup.take() {
                    done.detach();
                }
                cx.notify();
            });
        }));
    }

    fn clear_exclude_box(&mut self, cx: &mut Context<Self>) {
        self.exclude_box.found = None;
        self.exclude_box.lookup = None;
        let input = self.exclude_box.input.clone();
        input.update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
    }

    /// The settings changed: once a folder listed under the box is left out, the box is emptied
    /// and has the keyboard, for the next one (the button pressed is gone).
    pub(super) fn sync_exclude_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let excluded = &SettingsStore::global(cx).read(cx).settings.search_excluded;
        let taken = |folder: &PathBuf| excluded.iter().any(|e| arke_core::path::same(e, folder));
        if self.exclude_box.found().iter().any(taken) {
            self.clear_exclude_box(cx);
            window.focus(&self.exclude_box.input.focus_handle(cx), cx);
        }
    }
}
