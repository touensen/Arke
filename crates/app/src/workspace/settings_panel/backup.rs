// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings > General > Settings data > Backup: export settings to `.json` for another machine, or
//! import a backup.
//!
//! - Exports go to Downloads under a unique name and can be revealed in Arke afterwards.
//! - Import with Browse (the Windows "Open" dialog, run in its own process so its shell
//!   extensions never load into Arke, see `platform/src/windows/picker.rs`), by pasting a path and pressing
//!   Enter, or via the `.json` context menu entry. The previous settings are kept so the import
//!   can be undone.
//! - No save dialog: exports go to Downloads under a unique name.
//! - File I/O runs on background threads; the UI thread only gets the result.
//! - Tabs, window placement and recent folders are per machine. They are not exported and survive an import.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, SharedString, WeakEntity, Window, div,
    prelude::*, svg,
};
use rust_i18n::t;

use super::rows::{readable, row_desc};
use super::{Browse, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::{BackupError, Programs, Settings, SettingsStore};
use crate::shell::{KnownFolder, PlaceKind};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::Workspace;

/// What the last backup action did, shown in the card.
pub(super) enum BackupNote {
    Exported(PathBuf),
    /// Imported file name, the settings from before the import, for undo, and what the file would
    /// have Arke run that isn't here: only shown until the user adds it.
    Imported {
        name: String,
        before: Box<Settings>,
        programs: Programs,
    },
    Undone,
    Failed(String),
}

impl Workspace {
    /// Exports to Downloads, falling back to the user profile folder.
    pub(super) fn export_settings(&mut self, cx: &mut Context<Self>) {
        let explorer = self.active_view().read(cx);
        let places = Arc::clone(&explorer.places);
        let shell = Arc::clone(&explorer.services.shell);
        let folder = places
            .iter()
            .find(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Downloads)))
            .or_else(|| {
                places
                    .iter()
                    .find(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Profile)))
            })
            .map(|p| p.path.clone());
        let Some(folder) = folder else {
            self.note_backup(BackupNote::Failed(t!("backup.no_folder").into_owned()), cx);
            return;
        };
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let (tx, rx) = flume::bounded::<Result<PathBuf, BackupError>>(1);
        crate::explorer::spawn_thread("settings-export", move || {
            let result = (|| {
                let bytes = crate::settings::export_json(&settings)?;
                let stem = match shell.local_parts(std::time::SystemTime::now()) {
                    Some([y, m, d, ..]) => t!(
                        "backup.file_stem_dated",
                        date = format!("{y}-{m:02}-{d:02}")
                    )
                    .into_owned(),
                    None => t!("backup.file_stem").into_owned(),
                };
                let name =
                    arke_core::path::unique_file_name(&stem, "json", |n| folder.join(n).exists());
                let path = folder.join(name);
                std::fs::write(&path, bytes).map_err(|source| BackupError::Write {
                    path: path.clone(),
                    source,
                })?;
                Ok(path)
            })();
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let note = match result {
                    Ok(path) => BackupNote::Exported(path),
                    Err(e) => {
                        BackupNote::Failed(t!("backup.export_failed", error = e).into_owned())
                    }
                };
                this.note_backup(note, cx);
            });
        })
        .detach();
    }

    /// Shows `note` in the backup card, while Settings is open.
    fn note_backup(&self, note: BackupNote, cx: &mut Context<Self>) {
        if let Some(page) = &self.pages.settings {
            page.panel
                .update(cx, |panel, cx| panel.set_backup_note(note, cx));
        }
    }

    /// Context menu "Import Arke settings" on a `.json`: opens Settings > General and imports it.
    pub(in crate::workspace) fn import_settings_from_menu(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(&super::OpenSettings, window, cx);
        let panel = self.pages.settings.as_ref().map(|page| {
            page.panel.update(cx, |panel, cx| {
                panel.category = super::GENERAL;
                panel.expanded.insert("backup");
                cx.notify();
            });
            page.panel.downgrade()
        });
        import_settings(path, panel, cx);
    }
}

/// Imports from `path` on a background thread after checking it is an Arke settings file.
/// On success applies it and keeps the previous settings; `panel` notes how it went.
pub(super) fn import_settings(
    path: PathBuf,
    panel: Option<WeakEntity<SettingsPanel>>,
    cx: &mut App,
) {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let (tx, rx) = flume::bounded::<Result<Settings, BackupError>>(1);
    crate::explorer::spawn_thread("settings-import", move || {
        let result = std::fs::read(&path)
            .map_err(|source| match source.kind() {
                std::io::ErrorKind::NotFound => BackupError::Missing { path: path.clone() },
                _ => BackupError::Read {
                    path: path.clone(),
                    source,
                },
            })
            .and_then(|bytes| crate::settings::parse_export(&bytes));
        let _ = tx.send(result);
    });
    cx.spawn(async move |cx| {
        let Ok(result) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| {
            let note = match result {
                Ok(imported) => {
                    let store = SettingsStore::global(cx);
                    let before = store.read(cx).settings.clone();
                    let programs = before.offered_by(&imported);
                    store.update(cx, |s, cx| {
                        s.update(|st| *st = st.imported(imported), cx);
                    });
                    BackupNote::Imported {
                        name,
                        before: Box::new(before),
                        programs,
                    }
                }
                Err(e) => BackupNote::Failed(
                    t!("backup.import_failed", name = name, error = e).into_owned(),
                ),
            };
            if let Some(panel) = panel {
                let _ = panel.update(cx, |panel, cx| panel.set_backup_note(note, cx));
            }
        });
    })
    .detach();
}

impl SettingsPanel {
    /// Undo: restores the pre-import settings, keeping the current tabs, window placement and recent folders.
    fn undo_import(&mut self, cx: &mut Context<Self>) {
        let Some(BackupNote::Imported { before, .. }) = self.backup.take() else {
            return;
        };
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| *st = st.before_import(*before), cx);
        });
        self.set_backup_note(BackupNote::Undone, cx);
    }

    /// "Add these commands": what the imported file runs joins the user's own.
    fn add_imported_programs(&mut self, cx: &mut Context<Self>) {
        let Some(BackupNote::Imported { programs, .. }) = &mut self.backup else {
            return;
        };
        let programs = std::mem::take(programs);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.take_programs(programs), cx);
        });
        cx.notify();
    }

    fn set_backup_note(&mut self, note: BackupNote, cx: &mut Context<Self>) {
        self.backup = Some(note);
        self.expanded.insert("backup");
        cx.notify();
    }

    /// Import path field. Enter imports (quotes from Explorer's "Copy as path" are stripped), Esc cancels.
    pub(super) fn on_import_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *event == InputEvent::Changed {
            return;
        }
        if *event == InputEvent::Confirm {
            let text = input.read(cx).committed_text();
            let text = text.trim().trim_matches('"').trim().to_string();
            if !text.is_empty() {
                input.update(cx, |input, cx| input.set_text("", cx));
                import_settings(PathBuf::from(text), Some(cx.entity().downgrade()), cx);
            }
        }
        window.focus(&self.focus, cx);
    }
}

/// Summary text on the right side of the card.
pub(super) fn backup_summary() -> AnyElement {
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(t!("backup.summary").to_string())
        .into_any_element()
}

/// Expanded card content: export, import and result.
pub(super) fn backup_body(
    note: Option<&BackupNote>,
    input: &Entity<TextInput>,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let field = crate::components::field(input, window, cx)
        .flex_1()
        .min_w_0();
    div()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .child(section(
            t!("backup.export_title"),
            t!("backup.export_desc"),
            button(
                "backup-export",
                t!("backup.export"),
                true,
                cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Export)),
            ),
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_6())
                .child(section_text(
                    t!("backup.import_title"),
                    t!("backup.import_desc"),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(field)
                        .child(button(
                            "backup-browse",
                            t!("settings.browse"),
                            false,
                            cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(SettingsEvent::Browse(Browse::ImportSettings));
                            }),
                        )),
                ),
        )
        .children(note.map(|note| note_line(note, cx)))
        .children(match note {
            Some(BackupNote::Imported { programs, .. }) if *programs != Programs::default() => {
                Some(offered_programs(programs, cx))
            }
            _ => None,
        })
        .into_any_element()
}

/// What an imported file would have Arke run, each with its name and all of its command line: the
/// custom commands under their own names, the others under their settings'.
fn program_rows(programs: &Programs) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = (programs.commands.iter())
        .map(|command| (command.name.clone(), command.run.clone()))
        .collect();
    let mut add = |setting: Cow<'static, str>, line: &str| {
        if !line.trim().is_empty() {
            rows.push((setting.into_owned(), line.to_owned()));
        }
    };
    if let Some(line) = &programs.external_copy {
        add(t!("settings.external_copy"), line);
    }
    if let Some((line, switch)) = &programs.external_preview {
        add(t!("settings.external_preview"), line);
        add(t!("settings.external_preview_switch"), switch);
    }
    for program in &programs.open_with {
        let name = program.file_stem().unwrap_or_default().to_string_lossy();
        add(
            t!("menu.open_with", name = name),
            &program.to_string_lossy(),
        );
    }
    rows
}

/// What an imported file would have Arke run, and "Add these commands".
fn offered_programs(programs: &Programs, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let title = t!("owncmd.import_title").into_owned();
    div()
        .id("backup-commands")
        .debug_selector(|| "backup-commands".to_owned())
        .a11y_live(gpui::Role::Status, title.clone())
        .px(theme::s_12())
        .py(theme::s_12())
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .bg(theme::wash())
        .child(div().text_size(theme::fs_12()).child(title))
        .children(program_rows(programs).into_iter().map(|(name, line)| {
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(readable(name))
                .child(row_desc(line.into()))
        }))
        .child(div().flex().justify_end().child(button(
            "backup-add-commands",
            t!("owncmd.import_add"),
            false,
            cx.listener(|this, _: &ClickEvent, _, cx| this.add_imported_programs(cx)),
        )))
        .into_any_element()
}

fn section(title: Cow<'static, str>, desc: Cow<'static, str>, control: AnyElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(theme::s_12())
        .child(div().flex_1().min_w_0().child(section_text(title, desc)))
        .child(div().flex_none().child(control))
        .into_any_element()
}

fn section_text(title: Cow<'static, str>, desc: Cow<'static, str>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .text_size(theme::fs_14())
                .child(readable(title.into_owned())),
        )
        .child(row_desc(desc))
        .into_any_element()
}

fn button(
    id: &'static str,
    label: Cow<'static, str>,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    use crate::components::{Button, ButtonVariant};
    Button::new(id, label)
        .variant(if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Standard
        })
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

/// Result line: what happened, plus follow-up actions (reveal, undo).
fn note_line(note: &BackupNote, cx: &mut Context<SettingsPanel>) -> AnyElement {
    // A failure interrupts the screen reader; the rest wait their turn.
    let role = if matches!(note, BackupNote::Failed(_)) {
        gpui::Role::Alert
    } else {
        gpui::Role::Status
    };
    let (icon, color, text, action): (Icon, gpui::Rgba, String, Option<AnyElement>) = match note {
        BackupNote::Exported(path) => {
            let path = path.clone();
            (
                Icon::Check,
                theme::signal(),
                t!("backup.exported", path = path.display().to_string()).into_owned(),
                Some(button(
                    "backup-reveal",
                    t!("backup.reveal"),
                    false,
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Reveal(path.clone()));
                    }),
                )),
            )
        }
        BackupNote::Imported { name, .. } => (
            Icon::Check,
            theme::signal(),
            t!("backup.imported", name = name).into_owned(),
            Some(button(
                "backup-undo",
                t!("backup.undo"),
                false,
                cx.listener(|this, _: &ClickEvent, _, cx| this.undo_import(cx)),
            )),
        ),
        BackupNote::Undone => (
            Icon::Restore,
            theme::text_muted(),
            t!("backup.undone").into_owned(),
            None,
        ),
        BackupNote::Failed(why) => (Icon::Close, theme::danger(), why.clone(), None),
    };
    let text = SharedString::from(text);
    div()
        .id("backup-note")
        // Read out as it appears: a screen reader hears how the export or import went.
        .a11y_live(role, text.clone())
        .px(theme::s_12())
        .py(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .bg(theme::wash())
        .child(
            svg()
                .path(icon.path())
                .flex_none()
                .size(theme::icon_sm())
                .text_color(color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::fs_12())
                .child(text),
        )
        .children(action)
        .min_h(crate::theme::scaled_px(36.))
        .into_any_element()
}
