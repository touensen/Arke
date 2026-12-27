// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's own commands (`custom_commands.rs`) on what the list shows: which the menus offer,
//! and running one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Context, Window};
use rust_i18n::t;

use super::{AppEvent, Explorer, spawn_thread};
use crate::custom_commands::{RunCustomCommand, find, not_started, problem};
use crate::settings::SettingsStore;

impl Explorer {
    /// The commands offered on `targets` (nothing: the folder shown), in the user's order, each
    /// with its name. None off this PC's disks, where a program has no path to open.
    pub(super) fn custom_rows(
        &self,
        targets: &[(PathBuf, bool)],
        cx: &mut App,
    ) -> Vec<(&'static str, String)> {
        let commands = &SettingsStore::global(cx).read(cx).settings.commands;
        if commands.is_empty() || !self.reaches_programs(targets) {
            return Vec::new();
        }
        commands
            .iter()
            .filter(|c| c.suits(targets))
            .map(|c| (c.key(), c.name.clone()))
            .collect()
    }

    /// Whether programs can open `targets`, or the folder shown when there are none.
    fn reaches_programs(&self, targets: &[(PathBuf, bool)]) -> bool {
        let reached = |path: &Path| {
            !arke_core::site::off_disk(path) && !arke_core::archive_path::in_archive(path)
        };
        if targets.is_empty() {
            self.current_path().is_some_and(reached)
        } else {
            targets.iter().all(|(path, _)| reached(path))
        }
    }

    /// From the command palette or a shortcut: on what is selected.
    pub(super) fn on_run_custom(
        &mut self,
        action: &RunCustomCommand,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.menu_targets();
        self.run_custom(action.0, &targets, cx);
    }

    /// Runs the command of `key` on `targets`, or on the folder shown when there are none. One
    /// that isn't for them says so.
    pub(super) fn run_custom(&self, key: &str, targets: &[(PathBuf, bool)], cx: &mut App) {
        let commands = &SettingsStore::global(cx).read(cx).settings.commands;
        let Some(command) = find(commands, key).cloned() else {
            return;
        };
        let tx = self.events_tx.clone();
        let failed =
            |name: &str, error: &str| t!("owncmd.failed", name = name, error = error).into_owned();
        if !self.reaches_programs(targets) || !command.suits(targets) {
            let text = t!("owncmd.not_for_this", name = command.name).into_owned();
            let _ = tx.send(AppEvent::Notice(Err(text)));
            return;
        }
        let parsed = match command.parsed() {
            Ok(parsed) => parsed,
            Err(err) => {
                let text = failed(&command.name, &problem(&err));
                let _ = tx.send(AppEvent::Notice(Err(text)));
                return;
            }
        };
        let (items, dir): (Vec<PathBuf>, PathBuf) = if let Some((first, _)) = targets.first() {
            (
                targets.iter().map(|(path, _)| path.clone()).collect(),
                first.parent().unwrap_or(first).to_path_buf(),
            )
        } else {
            // The folder is what an empty space's command is about, as in File Explorer.
            let Some(here) = self.current_path() else {
                return;
            };
            (vec![here.to_path_buf()], here.to_path_buf())
        };
        let shell = Arc::clone(&self.services.shell);
        spawn_thread("custom-command", move || {
            if let Err(err) = parsed.run_on(&*shell, &items, &dir) {
                let text = failed(&command.name, &not_started(&err));
                let _ = tx.send(AppEvent::Notice(Err(text)));
            }
        });
    }
}
