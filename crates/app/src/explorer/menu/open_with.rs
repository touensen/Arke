// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A file's "Open with", as in File Explorer (#821): a submenu opening to the right with the apps
//! Windows offers for the file's type, the apps added in Settings › Context menu, and "Choose
//! another app" (Windows' dialog, with "Always"). Its row keeps the access key "Open with…" had.
//!
//! The menu doesn't wait for the apps: they are read when the submenu first opens (after the
//! hover delay, or at once by a click or the keyboard), on a thread of their own
//! (`Shell::type_apps`), and take the place of "Loading…" when they come in. A menu closed by
//! then doesn't take them. Nothing is read for a menu whose submenu is never opened, and nothing
//! is kept for the next menu.
//!
//! Windows lists the apps and opens the file with one in the menu host (`shell_host.rs`), never
//! in Arke's process, which loads nothing third-party: an app may be started through objects of
//! its own in the process that asks. A host that fails, hangs or crashes leaves the submenu with
//! the apps added in Settings and "Choose another app".

use std::path::PathBuf;
use std::sync::Arc;

use gpui::Context;
use rust_i18n::t;

use super::access::own_access;
use super::{
    MenuCommand, MenuEntry, MenuItem, OpenWithApp, ShellMenuEvent, decorate, item, lab,
    open_with_list, placeholder,
};
use crate::assets::Icon;
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::media::MenuIcon;
use crate::settings::SettingsStore;
use crate::shell::{TypeApp, WindowRef};
use crate::theme;

/// The submenu's key (`MenuEntry::Submenu::key`): its entry in Settings › Context menu, as the
/// rows it took the place of.
pub(super) const OPEN_WITH: &str = "open_with";

/// A file's "Open with" submenu as it opens: "Loading…" where the type's apps come, the apps
/// added in Settings (`apps`), and "Choose another app".
pub(super) fn open_with_submenu(apps: &[OpenWithApp]) -> MenuEntry {
    use MenuCommand as C;
    let mut children = vec![placeholder(t!("menu.loading"))];
    children.extend(
        apps.iter()
            .enumerate()
            .map(|(ix, app)| item(app.name.clone(), None, C::OpenWith(ix))),
    );
    children.push(MenuEntry::Separator);
    children.push(item(
        lab("choose_other", t!("menu.choose_another_app")),
        None,
        C::ChooseApp,
    ));
    decorate(&mut children);
    let label = t!("menu.open_with_menu");
    // The letter "Open with…" had (H in English, as File Explorer's).
    let access = own_access("choose_app", &label, None);
    MenuEntry::Submenu {
        label: label.into(),
        access,
        enabled: true,
        icon: None,
        glyph: Some(Icon::OpenWith),
        children,
        shell: false,
        lazy: None,
        key: Some(OPEN_WITH),
        pin: None,
    }
}

/// The row of the `ix`th app Windows offers: its name, with its icon (Arke's "Open with" icon
/// for a packaged app, whose icon isn't in a file).
fn type_app_row(ix: usize, app: &TypeApp) -> MenuEntry {
    let icon = app
        .icon
        .clone()
        .and_then(crate::media::to_render_image)
        .map(MenuIcon::new);
    match item(app.name.clone(), None, MenuCommand::OpenWithType(ix)) {
        MenuEntry::Item(row) => MenuEntry::Item(MenuItem {
            glyph: icon.is_none().then_some(Icon::OpenWith),
            icon,
            ..row
        }),
        other => other,
    }
}

/// Whether `entry` is a file's "Open with" submenu.
fn is_open_with(entry: &MenuEntry) -> bool {
    matches!(
        entry,
        MenuEntry::Submenu {
            key: Some(OPEN_WITH),
            ..
        }
    )
}

/// The apps Windows offers that aren't among the ones added in Settings (`added`, their
/// programs): one added there shows once, as added.
fn not_added(apps: Vec<TypeApp>, added: &[PathBuf]) -> Vec<TypeApp> {
    apps.into_iter()
        .filter(|app| {
            !added
                .iter()
                .any(|exe| exe.as_os_str().eq_ignore_ascii_case(&app.id))
        })
        .collect()
}

/// Whether `entries` have a row for an app added in Settings, in a submenu too.
fn has_added_apps(entries: &[MenuEntry]) -> bool {
    entries.iter().any(|entry| match entry {
        MenuEntry::Item(row) => matches!(row.command, MenuCommand::OpenWith(_)),
        MenuEntry::Submenu { children, .. } => has_added_apps(children),
        _ => false,
    })
}

/// Gives the rows of `command` (an added app's or one of the user's commands), in submenus too,
/// `icon` in the place of Arke's generic glyph.
fn give_program_icon(entries: &mut [MenuEntry], command: MenuCommand, icon: &MenuIcon) {
    for entry in entries {
        match entry {
            MenuEntry::Item(row) if row.command == command => {
                row.icon = Some(icon.clone());
                row.glyph = None;
            }
            MenuEntry::Submenu { children, .. } => give_program_icon(children, command, icon),
            _ => {}
        }
    }
}

impl Explorer {
    /// The menu just shown has rows for apps added in Settings, or commands of the user's own:
    /// reads their programs' own icons, off the UI thread, and the rows keep Arke's generic glyph
    /// (a command the icon it last had) until (and unless) they come in.
    pub(super) fn request_added_app_icons(&self, cx: &mut gpui::App) {
        let Some(menu) = self.context_menu.open.as_ref() else {
            return;
        };
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let mut programs: Vec<(MenuCommand, PathBuf)> = Vec::new();
        if has_added_apps(&menu.entries) {
            let apps = open_with_list(settings).into_iter().enumerate();
            programs.extend(apps.map(|(ix, app)| (MenuCommand::OpenWith(ix), app.exe)));
        }
        for entry in super::submenus::main_rows(&menu.entries) {
            if let MenuEntry::Item(row) = entry
                && let MenuCommand::Custom(key) = row.command
                && let Some(command) = crate::custom_commands::find(&settings.commands, key)
                && let Ok(line) = command.parsed()
            {
                programs.push((row.command, line.program));
            }
        }
        if programs.is_empty() {
            return;
        }
        let serial = menu.serial;
        let icon_px =
            crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("open-with-icons", move || {
            // A program that has no icon to read is left out: its rows keep the glyph.
            let icons: Vec<(MenuCommand, arke_core::thumbs::Thumbnail)> = programs
                .into_iter()
                .filter_map(|(command, exe)| {
                    let icon = crate::custom_commands::program_icon(&*shell, &exe, icon_px)?;
                    Some((command, icon))
                })
                .collect();
            if !icons.is_empty() {
                let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::AddedAppIcons {
                    menu: serial,
                    icons,
                }));
            }
        });
    }

    /// The icons of the added apps and the user's commands came in, for the menu `serial`.
    pub(super) fn handle_added_app_icons(
        &mut self,
        serial: u64,
        icons: Vec<(MenuCommand, arke_core::thumbs::Thumbnail)>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.serial == serial)
        else {
            return;
        };
        for (command, thumbnail) in icons {
            let Some(icon) = crate::media::to_render_image(thumbnail).map(MenuIcon::new) else {
                continue;
            };
            if let MenuCommand::Custom(key) = command {
                // For the next menu, and Settings.
                crate::menu_pin_looks::remember(key, Some(&icon), false);
            }
            give_program_icon(&mut menu.entries, command, &icon);
        }
        cx.notify();
    }

    /// Row `ix` at `level` is opening: when it is a file's "Open with", reads the apps Windows
    /// offers for the file's type, once per menu, off the UI thread.
    pub(super) fn read_type_apps(&mut self, level: usize, ix: usize) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        if menu.type_apps_asked || !menu.level(level).get(ix).is_some_and(is_open_with) {
            return;
        }
        let Some((path, false)) = menu.targets.first().cloned() else {
            return;
        };
        menu.type_apps_asked = true;
        let serial = menu.serial;
        let icon_px =
            crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("open-with-apps", move || {
            let apps = shell.type_apps(&path, icon_px);
            let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::TypeApps {
                menu: serial,
                apps,
            }));
        });
    }

    /// The apps for a file's "Open with" came in, for the menu `serial`: they take the place of
    /// "Loading…", the rows below keep the highlight, and the keyboard, if it went in while
    /// they were read and hasn't moved since, lands on the first of them.
    pub(super) fn handle_type_apps(
        &mut self,
        serial: u64,
        apps: Vec<TypeApp>,
        cx: &mut Context<Self>,
    ) {
        let added: Vec<PathBuf> = open_with_list(&SettingsStore::global(cx).read(cx).settings)
            .into_iter()
            .map(|app| app.exe)
            .collect();
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.serial == serial)
        else {
            return;
        };
        // In the menu itself, or in one of the user's submenus.
        let Some(path) = menu.main_row(is_open_with) else {
            return;
        };
        let apps = not_added(apps, &added);
        let rows: Vec<MenuEntry> = apps
            .iter()
            .enumerate()
            .map(|(ix, app)| type_app_row(ix, app))
            .collect();
        menu.type_apps = apps;
        let is_open = menu.open == path;
        let Some(children) = menu.rows_at_mut(&path) else {
            return;
        };
        // "Loading…" is the first row until now.
        let loading = matches!(
            children.first(),
            Some(MenuEntry::Item(row)) if !row.enabled && row.command == MenuCommand::MoreOptions
        );
        if !loading {
            return;
        }
        let before = children.len();
        let first_before = children.iter().position(MenuEntry::selectable);
        children.splice(0..1, rows);
        // No apps at all: no separator above "Choose another app".
        if matches!(children.first(), Some(MenuEntry::Separator)) {
            children.remove(0);
        }
        let after = children.len();
        let first_now = children.iter().position(MenuEntry::selectable);
        // Rows came or went at the top only: the ones below keep their distance from the end.
        if is_open {
            menu.highlighted = match menu.highlighted {
                Some(h) if menu.keyboard && Some(h) == first_before => first_now,
                Some(h) => (h + after).checked_sub(before),
                None if menu.keyboard => first_now,
                None => None,
            };
        }
        cx.notify();
    }

    /// Opens `path` with the app Windows names `id` (its "Open with" submenu's row), from this
    /// view in its order, as a double-click opens it (#2172). Should Windows no longer offer it
    /// for the type, its "Choose another app" dialog opens instead.
    pub(super) fn open_with_type_app(&self, path: PathBuf, id: String, owner: Option<WindowRef>) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let sort = Some(self.sort);
        spawn_thread("open-with", move || {
            let result = match shell.open_with_type_app(&path, &id, sort) {
                Ok(true) => Ok(()),
                Ok(false) => {
                    log::info!(
                        "{id} no longer opens {}: choosing another app",
                        path.display()
                    );
                    shell.choose_app(&path, owner)
                }
                Err(e) => Err(e),
            };
            if let Err(err) = result {
                let name = path
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned());
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.open_failed",
                    name = name,
                    error = err
                )
                .into_owned())));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{has_added_apps, not_added, open_with_submenu};
    use crate::explorer::menu::{MenuCommand, OpenWithApp, item};
    use crate::shell::TypeApp;

    #[test]
    fn rows_of_added_apps_are_found_in_a_submenu_too() {
        let app = |name: &str| OpenWithApp {
            name: name.to_owned(),
            exe: PathBuf::from(format!(r"C:\Tools\{name}.exe")),
        };
        assert!(!has_added_apps(&[item(
            "Open".to_owned(),
            None,
            MenuCommand::Open
        )]));
        assert!(has_added_apps(&[item(
            "Tool".to_owned(),
            None,
            MenuCommand::OpenWith(0)
        )]));
        // A file's "Open with" has them below its own row; with none added, there is nothing.
        assert!(has_added_apps(&[open_with_submenu(&[app("Tool")])]));
        assert!(!has_added_apps(&[open_with_submenu(&[])]));
    }

    fn app(id: &str) -> TypeApp {
        TypeApp {
            id: id.to_owned(),
            name: id.to_owned(),
            icon: None,
        }
    }

    #[test]
    fn an_app_added_in_settings_is_listed_once() {
        let added = [PathBuf::from(r"C:\Tools\Notepad++\notepad++.exe")];
        let apps = vec![
            app(r"C:\Windows\notepad.exe"),
            app(r"c:\tools\notepad++\NOTEPAD++.EXE"),
        ];
        let kept: Vec<String> = not_added(apps, &added).into_iter().map(|a| a.id).collect();
        assert_eq!(kept, [r"C:\Windows\notepad.exe"]);
    }
}
