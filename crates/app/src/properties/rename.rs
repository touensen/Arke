// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Renaming the item in the window, by the same steps as in the list: a new extension is asked
//! about first, the rename runs as the list's does, tabs and favorites follow it, and one refused
//! for lack of permission is offered as administrator (#586). What there is to ask is asked in
//! this window, in a dialog with the list's words and keys.

use arke_core::filetype::{FileKind, file_kind};
use gpui::{
    AnyElement, App, ClickEvent, Context, MouseDownEvent, Window, anchored, deferred, point,
    prelude::*, px,
};
use rust_i18n::t;

use super::{Msg, Properties, is_drive_root};
use crate::components::{Button, Dialog, DialogButtons};
use crate::explorer::ops::{JobEnv, RenameEnd};
use crate::explorer::{
    ConfirmButton, ConfirmKeys, Explorer, admin_item, confirm_keys, elevate, extension_changed,
    spawn_thread,
};
use crate::settings::SettingsStore;
use crate::shell::{FileOp, OpOutcome};
use crate::theme;

/// Where renaming the item stands.
#[derive(Default)]
pub(super) struct Rename {
    /// One was sent and hasn't ended.
    running: bool,
    /// The open question about one.
    ask: Option<RenameAsk>,
    /// That question has taken the keyboard.
    has_keys: bool,
    /// A question answered no, fading out.
    closing: Option<crate::motion::Leaving<RenameAsk>>,
}

/// A question about the rename `op`.
struct RenameAsk {
    op: FileOp,
    about: About,
    keys: ConfirmKeys,
}

#[derive(Clone, Copy)]
enum About {
    /// Its name has another extension.
    Extension,
    /// It was refused for lack of permission: run it as administrator? `waiting`: the system's
    /// prompt is up.
    Admin { kind: FileKind, waiting: bool },
}

impl RenameAsk {
    const fn waiting(&self) -> bool {
        matches!(self.about, About::Admin { waiting: true, .. })
    }
}

impl Properties {
    pub(super) fn revert_name(&mut self, cx: &mut Context<Self>) {
        let name = self.name.clone();
        self.name_input
            .update(cx, |input, cx| input.set_text(name, cx));
        self.name_error = None;
        cx.notify();
    }

    /// Renames to what is typed, if that is a change.
    pub(super) fn commit_name(&mut self, window: &Window, cx: &mut Context<Self>) {
        // The box gives the keyboard up to a question about this very name.
        if self.rename.running || self.rename.ask.is_some() {
            return;
        }
        let Some(row) = self.single().filter(|r| !is_drive_root(&r.path)) else {
            return;
        };
        let (path, is_file) = (row.path.clone(), !row.entry.is_dir_like());
        let typed = self.name_input.read(cx).text().trim().to_owned();
        if typed.is_empty() || typed == self.name {
            return;
        }
        if let Some(problem) = crate::explorer::commit_problem(&typed) {
            self.name_error = Some(problem.to_string());
            cx.notify();
            return;
        }
        let warn = SettingsStore::global(cx)
            .read(cx)
            .settings
            .warn_extension_change;
        let new_extension = is_file && extension_changed(&self.name, &typed);
        let op = FileOp::Rename {
            path,
            new_name: typed,
        };
        if new_extension && warn {
            self.ask_about_rename(op, About::Extension, cx);
        } else {
            self.run_rename(op, false, window, cx);
        }
    }

    fn ask_about_rename(&mut self, op: FileOp, about: About, cx: &mut Context<Self>) {
        let keys = ConfirmKeys::new(cx);
        self.rename.ask = Some(RenameAsk { op, about, keys });
        cx.notify();
    }

    fn run_rename(&mut self, op: FileOp, as_admin: bool, window: &Window, cx: &App) {
        self.rename.running = true;
        let env = JobEnv::outside_pane(&self.services, Explorer::owner_from(window), cx);
        let tx = self.tx.clone();
        spawn_thread("properties-rename", move || {
            let end = env.rename(&op, as_admin);
            let _ = tx.send(Msg::Renamed { op, end, as_admin });
        });
    }

    /// A rename ended.
    pub(super) fn rename_ended(
        &mut self,
        op: FileOp,
        end: RenameEnd,
        as_admin: bool,
        cx: &mut Context<Self>,
    ) {
        self.rename.running = false;
        if end.refused {
            // A no at the system's prompt: back to the question.
            if let Some(ask) = &mut self.rename.ask
                && let About::Admin { waiting, .. } = &mut ask.about
            {
                *waiting = false;
            }
            return;
        }
        if as_admin {
            self.rename.ask = None;
        }
        let FileOp::Rename { path, new_name } = &op else {
            return;
        };
        match end.result {
            Ok(OpOutcome::Done) => {
                self.name_error = None;
                let to = path.with_file_name(new_name);
                // Tabs showing the folder (or one under it) follow it (#690), and so do the
                // favorites.
                crate::workspace::follow_own_renames(&[(path.clone(), to.clone())], cx);
                self.renamed(to, new_name);
                if let Some(undo) = end.undo {
                    let redo = crate::shell::redo_of(&op, &undo);
                    crate::explorer::UndoHistory::push(cx, op.verb(), undo, redo, true);
                }
            }
            // Cancelled in Windows' own dialog (a name that is taken, say): nothing changed.
            Ok(OpOutcome::Cancelled) => {}
            Err(error) => {
                let shell = &self.services.shell;
                let can = !as_admin
                    && elevate::elevation_of(&op, &error).is_some()
                    && shell.can_elevate(std::slice::from_ref(path));
                if can {
                    let kind = self
                        .single()
                        .map_or(FileKind::Other, |row| file_kind(&row.entry));
                    let about = About::Admin {
                        kind,
                        waiting: false,
                    };
                    self.ask_about_rename(op, about, cx);
                } else {
                    self.name_error = Some(t!("props.rename_failed", error = error).into_owned());
                }
            }
        }
    }

    /// Yes: rename with the new extension, or as administrator, with the question up until the
    /// system's prompt is answered.
    fn rename_yes(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(ask) = &mut self.rename.ask else {
            return;
        };
        let op = ask.op.clone();
        match &mut ask.about {
            About::Extension => {
                self.rename.ask = None;
                self.run_rename(op, false, window, cx);
            }
            About::Admin { waiting, .. } => {
                if std::mem::replace(waiting, true) {
                    return;
                }
                self.run_rename(op, true, window, cx);
            }
        }
        cx.notify();
    }

    /// No: the item keeps its name, and the box shows it again.
    fn rename_no(&mut self, cx: &mut Context<Self>) {
        if self.rename.ask.as_ref().is_some_and(RenameAsk::waiting) {
            return;
        }
        if let Some(ask) = self.rename.ask.take() {
            crate::motion::Leaving::start(self, ask, |this| &mut this.rename.closing, cx);
            self.revert_name(cx);
        }
    }

    fn open_rename_keys(&mut self) -> Option<&mut ConfirmKeys> {
        self.rename.ask.as_mut().map(|ask| &mut ask.keys)
    }

    fn press_rename_ask(
        &mut self,
        button: ConfirmButton,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match button {
            ConfirmButton::Ok => self.rename_yes(window, cx),
            ConfirmButton::Cancel => self.rename_no(cx),
            // It has only those two.
            ConfirmButton::Between => {}
        }
    }

    /// The question takes the keyboard the first time it is drawn; once it is gone the window has
    /// it again.
    pub(super) fn sync_rename_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ask) = &self.rename.ask {
            if !std::mem::replace(&mut self.rename.has_keys, true) {
                window.focus(&ask.keys.ok, cx);
            }
        } else if std::mem::take(&mut self.rename.has_keys) {
            window.focus(&self.focus, cx);
        }
    }

    /// The question about a rename, over the whole window, or the one answered no fading out.
    pub(super) fn rename_question(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (ask, leaving) = match (&self.rename.ask, &self.rename.closing) {
            (Some(ask), _) => (ask, None),
            (None, Some(ghost)) => (&ghost.value, Some(ghost.id("props-rename-leave"))),
            (None, None) => return None,
        };
        let FileOp::Rename { new_name, .. } = &ask.op else {
            return None;
        };
        let waiting = ask.waiting();
        let admin = matches!(ask.about, About::Admin { .. });
        let (dialog, ok) = match ask.about {
            About::Extension => (
                Dialog::new("props-rename-ask", t!("confirm.ext_title").into_owned())
                    .message(t!("confirm.ext_body", name = new_name.as_str()).into_owned())
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| this.rename_no(cx))),
                t!("confirm.ext_ok"),
            ),
            // Only its buttons or Esc close it, as the list's.
            About::Admin { kind, waiting } => (
                Dialog::new("props-rename-ask", elevate::sentence(&ask.op))
                    .child(admin_item(&ask.op, kind, waiting)),
                t!("elevate.continue"),
            ),
        };
        let dialog = dialog
            .alert(true)
            .viewport(window.viewport_size())
            .leaving(leaving)
            .focus_scope(&ask.keys.scope);
        let buttons = DialogButtons::new(
            Button::new("props-rename-cancel", t!("confirm.cancel").into_owned())
                .disabled(waiting)
                .track_focus(&ask.keys.cancel)
                .when(ask.keys.pressed(ConfirmButton::Cancel), |b| {
                    b.bg(theme::wash_strong())
                })
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.rename_no(cx))),
            Button::new("props-rename-ok", ok.into_owned())
                .when(admin, Button::uac_shield)
                .disabled(waiting)
                .track_focus(&ask.keys.ok)
                .when(ask.keys.pressed(ConfirmButton::Ok), |b| {
                    b.bg(theme::accent_pressed())
                })
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.rename_yes(window, cx)),
                ),
        );
        let dialog = confirm_keys(dialog, Self::open_rename_keys, Self::press_rename_ask, cx);
        Some(
            deferred(
                anchored()
                    .position(point(px(0.), px(0.)))
                    .child(dialog.buttons(buttons)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}
