// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Ctrl+T palette (Ctrl+Shift+P for commands) over the window: what it lists from this
//! window, and what a choice does.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::NavKind;
use arke_core::path::shown_text;
use gpui::{App, Context, Entity, SharedString, Window, prelude::*};
use rust_i18n::t;

use super::sides::Spot;
use super::{NewTab, OpenCommandPalette, OpenPalette, Workspace, home, sidebar};
use crate::explorer::{Explorer, Printers};
use crate::palette::{Candidate, Command, LocationPalette, PaletteEvent, Source, Target};

use crate::settings::{NewTabAction, SettingsStore};

/// What every "+" and "New tab" button and menu row says (tooltip and screen readers alike), and
/// the command whose key does what clicking it does, for the shortcut beside the name. They run
/// [`OpenPalette`], which follows "When you open a new tab", so both follow that setting: the
/// "New tab" command only opens on the current folder, and its key is shown only while that is
/// what a click does too (#2397).
pub(super) fn new_tab_button_hint(cx: &App) -> (SharedString, &'static str) {
    let (action, has_folder) = SettingsStore::try_global(cx).map_or_default(|store| {
        let settings = &store.read(cx).settings;
        (settings.new_tab, settings.new_tab_folder.is_some())
    });
    let (name, command) = hint_ids(action, has_folder, || {
        crate::commands::key_now("new_tab", cx).is_some()
    });
    (t!(name).into_owned().into(), command)
}

/// The name of what the New tab buttons and Ctrl+T do.
pub(crate) fn new_tab_label(cx: &App) -> String {
    new_tab_button_hint(cx).0.to_string()
}

/// [`new_tab_button_hint`] as the text's id and the command's.
fn hint_ids(
    action: NewTabAction,
    has_folder: bool,
    new_tab_has_key: impl FnOnce() -> bool,
) -> (&'static str, &'static str) {
    match (action, has_folder) {
        (NewTabAction::GoToFolder, _) | (NewTabAction::Folder, false) => {
            ("cmd.go_to_folder", "go_to_folder")
        }
        (NewTabAction::CurrentFolder, _) if new_tab_has_key() => ("sidebar.new_tab", "new_tab"),
        _ => ("sidebar.new_tab", "go_to_folder"),
    }
}

impl Workspace {
    /// Ctrl+T and the New tab buttons: the "Go to folder" box, or straight to a new tab with Home
    /// or on the current or a chosen folder, as set in settings (#90, #781).
    pub(super) fn open_palette(
        &mut self,
        _: &OpenPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        match (settings.new_tab, settings.new_tab_folder.clone()) {
            (NewTabAction::Folder, Some(folder)) => {
                let at = self.end_of_tabs();
                self.open_tab(folder, at, true, window, cx);
            }
            // Settings chooses it only along with its folder; a file edited by hand may not say.
            (NewTabAction::GoToFolder | NewTabAction::Folder, _) => {
                self.show_palette(false, window, cx);
            }
            (NewTabAction::Home, _) => self.open_home_tab(window, cx),
            (NewTabAction::CurrentFolder, _) => self.new_tab(&NewTab, window, cx),
        }
    }

    /// Ctrl+Shift+P: the box for commands, or the open one switched to commands.
    pub(super) fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.palette.open {
            Some((palette, _)) => palette.update(cx, LocationPalette::enter_commands),
            None => self.show_palette(true, window, cx),
        }
    }

    /// Runs a command from the palette: the box closes first, so it runs where focus returns to
    /// (the active pane).
    fn run_command(id: &str, window: &mut Window, cx: &mut App) {
        let Some(command) = crate::commands::find(id) else {
            return;
        };
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    // Off in Settings (#977): nothing new is kept.
                    if s.remember_commands {
                        crate::commands::remember(&mut s.recent_commands, id);
                    }
                },
                cx,
            );
        });
        let action = command.action();
        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
    }

    fn show_palette(&mut self, commands: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open.is_some() {
            return;
        }
        let current = self.current_dir(cx);
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut push =
            |label: String, icon: Option<crate::assets::Icon>, target: Target, source: Source| {
                if !candidates.iter().any(|c| c.label == label) {
                    candidates.push(Candidate {
                        label,
                        icon,
                        target,
                        source,
                    });
                }
            };
        for (ix, tab) in self.tabs.iter().enumerate() {
            if ix == self.active {
                continue;
            }
            if let Some(path) = tab.view().read(cx).display_path() {
                push(shown_text(path), None, Target::Tab(ix), Source::Tab);
            }
        }
        // The current folder is already the first entry ("New tab here"); do not list it again.
        let recent = SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .recent
            .clone();
        for path in recent.iter().filter(|p| **p != current) {
            push(
                shown_text(path),
                None,
                Target::Path(path.clone()),
                Source::Recent,
            );
        }
        for place in self.active_view().read(cx).places.iter() {
            push(
                place.path.display().to_string(),
                Some(sidebar::place_icon(place.kind)),
                Target::Path(place.path.clone()),
                Source::Place,
            );
        }
        // Saved workspaces last: they show once their name is typed (workspace/saved.rs).
        let saved: Vec<String> = crate::saved_workspaces::WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .list()
            .iter()
            .map(|w| w.name.clone())
            .collect();
        for name in saved {
            push(
                name.clone(),
                None,
                Target::Workspace(name),
                Source::Workspace,
            );
        }
        let shell = Arc::clone(&self.services.shell);
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let command_rows = crate::commands::palette_order(&settings.recent_commands)
            .into_iter()
            .map(|c| Command {
                id: c.id,
                label: c.label(cx),
                shortcut: crate::commands::shown_key(c, &settings.shortcuts, cx),
            })
            .collect();
        let palette = cx.new(|cx| {
            let mut palette =
                LocationPalette::new(current, candidates, command_rows, shell, window, cx);
            if commands {
                palette.enter_commands(cx);
            }
            palette
        });
        let subscription = cx.subscribe_in(&palette, window, Self::on_palette_event);
        self.palette.open = Some((palette, subscription));
        cx.notify();
    }

    /// Close the palette at once (a choice was made).
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.open = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Dismissed (Escape, clicking outside): the palette fades out.
    pub(super) fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((palette, _)) = self.palette.open.take() {
            crate::motion::Leaving::start(self, palette, |this| &mut this.palette.closing, cx);
        }
        self.close_palette(window, cx);
    }

    /// Opens `path` beside the pane `from_pane` of tab `tab_ix`, on the other side when there is
    /// one, else splitting first (the palette's Shift+Enter, a folder's "Open in split pane").
    pub(super) fn open_in_split(
        &mut self,
        tab_ix: usize,
        from_pane: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = Spot {
            tab: tab_ix,
            pane: from_pane,
        };
        if let Some(beside) = self.beside(from) {
            // A page over that side gives way to the folder.
            let view = self.view_at(beside).clone();
            self.activate_pane(beside.tab, beside.pane, window, cx);
            // A pinned tab keeps its folder: beside it another one, on the same side.
            if self.active_pinned_elsewhere(&path, cx) {
                self.open_child_tab(beside.tab, path, true, window, cx);
            } else {
                view.update(cx, |e, cx| e.navigate(path, NavKind::New, cx));
            }
        } else {
            self.split(tab_ix, path, window, cx);
            self.active_view()
                .update(cx, |e, _| e.printers = Printers::HandOver);
        }
    }

    /// Folders dropped on the split button of `source` (#2405): one opens beside it; of two the
    /// first opens in it and the second beside.
    pub(super) fn open_beside(
        &mut self,
        source: &Entity<Explorer>,
        folders: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab, pane)) = self.locate(source) else {
            return;
        };
        let (here, beside) = match folders {
            [one] => (None, one),
            [first, second] => (Some(first), second),
            _ => return,
        };
        self.activate_pane(tab, pane, window, cx);
        if let Some(here) = here {
            // A pinned tab keeps its folder: another tab next to it shows the first one.
            if self.active_pinned_elsewhere(here, cx) {
                self.open_child_tab(tab, here.clone(), true, window, cx);
            } else {
                let here = here.clone();
                source.update(cx, |e, cx| e.navigate(here, NavKind::New, cx));
            }
        }
        let now = self.spot_in_use();
        self.open_in_split(now.tab, now.pane, beside.clone(), window, cx);
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<LocationPalette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaletteEvent::Chosen {
            target,
            split,
            source,
        } = event
        else {
            self.dismiss_palette(window, cx);
            return;
        };
        self.close_palette(window, cx);
        let path = match target {
            Target::Tab(ix) if !split => {
                self.activate(*ix, window, cx);
                return;
            }
            Target::Tab(ix) => match self.tabs.get(*ix) {
                Some(tab) => tab
                    .view()
                    .read(cx)
                    .display_path()
                    .map_or_else(home, Path::to_path_buf),
                None => return,
            },
            Target::Path(path) => path.clone(),
            Target::WebPage(url) => {
                super::update_page::open_url(url, cx);
                return;
            }
            Target::Workspace(name) => {
                self.open_saved_workspace(name, window, cx);
                return;
            }
            Target::Command(id) => {
                Self::run_command(id, window, cx);
                return;
            }
        };

        if *split {
            let tab_ix = self.active;
            let from_pane = self.tabs[tab_ix].active_pane;
            self.open_in_split(tab_ix, from_pane, path, window, cx);
        } else {
            let at = self.end_of_tabs();
            if *source == Source::Current {
                // "New tab here" (the row of an empty box) asks for a second tab on this folder.
                // The same path typed goes through the one-tab-per-folder check like any other.
                self.open_tab(path, at, true, window, cx);
            } else {
                self.open_folder_tab(path, at, true, window, cx);
            }
        }
    }
}

#[cfg(test)]
mod hint_tests {
    use super::{NewTabAction, hint_ids};

    /// #2397: the key shown is one that does what the click does.
    #[test]
    fn the_key_beside_the_plus_does_what_it_does() {
        let of = |action, folder, key| hint_ids(action, folder, || key);
        let go_to = ("cmd.go_to_folder", "go_to_folder");
        let new_tab = ("sidebar.new_tab", "go_to_folder");
        // "New tab" opens on the current folder: it is not what these clicks do.
        assert_eq!(of(NewTabAction::GoToFolder, false, true), go_to);
        assert_eq!(of(NewTabAction::Folder, false, true), go_to);
        assert_eq!(of(NewTabAction::Folder, true, true), new_tab);
        assert_eq!(of(NewTabAction::Home, false, true), new_tab);
        assert_eq!(
            of(NewTabAction::CurrentFolder, false, true),
            ("sidebar.new_tab", "new_tab")
        );
        assert_eq!(of(NewTabAction::CurrentFolder, false, false), new_tab);
    }
}
