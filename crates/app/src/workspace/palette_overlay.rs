//! The Ctrl+T palette (Ctrl+Shift+P for commands) over the window: what it lists from this
//! window, and what a choice does.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::NavKind;
use gpui::{App, Context, Entity, Window, prelude::*};

use super::{NewTab, OpenCommandPalette, OpenPalette, Workspace, home, sidebar};
use crate::palette::{Candidate, Command, LocationPalette, PaletteEvent, Source, Target};
use crate::settings::{NewTabAction, SettingsStore};

impl Workspace {
    /// Ctrl+T and the New tab buttons: the "Go to folder" box, or straight to a new tab with Home
    /// or on the current folder, as set in settings (#90).
    pub(super) fn open_palette(
        &mut self,
        _: &OpenPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match SettingsStore::global(cx).read(cx).settings.new_tab {
            NewTabAction::GoToFolder => self.show_palette(false, window, cx),
            NewTabAction::Home => self.open_home_tab(window, cx),
            NewTabAction::CurrentFolder => self.new_tab(&NewTab, window, cx),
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
                push(
                    path.display().to_string(),
                    None,
                    Target::Tab(ix),
                    Source::Tab,
                );
            }
        }
        // The current folder is already the first entry ("New tab here"); do not list it again.
        let recent = SettingsStore::global(cx).read(cx).settings.recent.clone();
        for path in recent.iter().filter(|p| **p != current) {
            push(
                path.display().to_string(),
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
                label: c.label(),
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

    /// Opens `path` in the side of tab `tab_ix` that isn't `from_pane`, splitting the tab first
    /// when it isn't (the palette's Shift+Enter, a folder's "Open in split pane").
    pub(super) fn open_in_split(
        &mut self,
        tab_ix: usize,
        from_pane: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs[tab_ix].is_split() {
            let other = 1 - from_pane.min(1);
            let view = self.tabs[tab_ix].panes[other].view.clone();
            view.update(cx, |e, cx| e.navigate(path, NavKind::New, cx));
            self.activate_pane(tab_ix, other, window, cx);
        } else {
            self.split(tab_ix, path, window, cx);
        }
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<LocationPalette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PaletteEvent::Chosen { target, split } = event else {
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
            let at = self.tabs.len();
            if crate::explorer::same_folder(&path, &self.current_dir(cx)) {
                // "New tab here" asks for a second tab on this folder.
                self.open_tab(path, at, true, window, cx);
            } else {
                self.open_folder_tab(path, at, true, window, cx);
            }
        }
    }
}
