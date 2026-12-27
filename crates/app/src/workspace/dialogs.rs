// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The dialogs the window opens over its tabs: Arke's own network sign-in and connect dialog, and
//! the password of an archive being extracted (#346) or looked into (#515), asked for one archive
//! after another when several want one (#407).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Subscription, Window};

use super::Workspace;
use super::events::reopen_path_after_sign_in;
use crate::archive_password::{
    ArchivePasswordDialog, ArchivePasswordEvent, PasswordAsk, PasswordQuestion,
};
use crate::explorer::Explorer;
use crate::motion::Leaving;
use crate::net_dialog::{NetDialog, NetDialogEvent, NetDialogKind};
use crate::settings::SettingsStore;

/// The window's dialogs: the network dialog and the archive password dialog while they are open,
/// and the archives waiting for theirs. Only this module opens and closes them; the window draws
/// them through [`Dialogs::net`] and [`Dialogs::archive_password`].
#[derive(Default)]
pub(super) struct Dialogs {
    /// Network login/connect dialog.
    net: Option<NetDialogSlot>,
    /// An archive's password, asked when extracting it (#346).
    archive_password: Option<ArchivePasswordSlot>,
    /// Further archives asking for their password while that dialog is open (several extracted
    /// at once, #407): asked one after another.
    password_waiting: Vec<Wanted>,
    /// A cancelled network dialog fading out (it draws itself leaving).
    net_closing: Option<Leaving<Entity<NetDialog>>>,
    /// A cancelled archive password dialog fading out.
    password_closing: Option<Leaving<Entity<ArchivePasswordDialog>>>,
}

impl Dialogs {
    /// The network dialog to draw: the open one, or a cancelled one fading out.
    pub(super) fn net(&self) -> Option<Entity<NetDialog>> {
        self.net.as_ref().map_or_else(
            || self.net_closing.as_ref().map(|ghost| ghost.value.clone()),
            |slot| Some(slot.dialog.clone()),
        )
    }

    /// The archive password dialog to draw: the open one, or a cancelled one fading out.
    pub(super) fn archive_password(&self) -> Option<Entity<ArchivePasswordDialog>> {
        self.archive_password.as_ref().map_or_else(
            || {
                self.password_closing
                    .as_ref()
                    .map(|ghost| ghost.value.clone())
            },
            |slot| Some(slot.dialog.clone()),
        )
    }
}

/// Open archive password dialog, and what wants the password.
struct ArchivePasswordSlot {
    dialog: Entity<ArchivePasswordDialog>,
    wanted: Wanted,
    _events: Subscription,
}

/// What wants an archive's password.
enum Wanted {
    /// A pane, to extract the archive with it.
    Extract(Entity<Explorer>, PasswordAsk),
    /// Something in the background, which waits for it.
    Answer(PasswordQuestion),
}

impl Wanted {
    /// The archive's name, and whether the last password was wrong.
    fn asks(&self) -> (String, bool) {
        match self {
            Self::Extract(_, ask) => {
                let name = ask.archive.file_name().map_or_else(
                    || ask.archive.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                (name, ask.wrong)
            }
            Self::Answer(question) => (question.name.clone(), question.wrong),
        }
    }
}

/// Open network dialog, plus the tab and path to reopen after a successful login.
struct NetDialogSlot {
    dialog: Entity<NetDialog>,
    after: Option<(Entity<Explorer>, PathBuf)>,
    _events: Subscription,
}

impl Workspace {
    /// Opens Arke's network login/connect dialog.
    pub(crate) fn open_net_dialog(
        &mut self,
        kind: NetDialogKind,
        after: Option<(Entity<Explorer>, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let remotes = Arc::clone(&self.services.remotes);
        let dialog = cx.new(|cx| NetDialog::new(kind, shell, remotes, window, cx));
        let events = cx.subscribe_in(&dialog, window, Self::on_net_dialog);
        self.dialogs.net = Some(NetDialogSlot {
            dialog,
            after,
            _events: events,
        });
        cx.notify();
    }

    /// Asks for the password of the archive `view` is extracting; that pane then extracts with it.
    pub(super) fn ask_password(
        &mut self,
        view: &Entity<Explorer>,
        ask: &PasswordAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.want_password(Wanted::Extract(view.clone(), ask.clone()), window, cx);
    }

    /// Asks for the password something in the background waits for. The dialog goes by itself when
    /// that stops waiting.
    pub(crate) fn answer_password(
        &mut self,
        question: PasswordQuestion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.want_password(Wanted::Answer(question), window, cx);
    }

    fn want_password(&mut self, wanted: Wanted, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialogs.archive_password.is_some() {
            self.dialogs.password_waiting.push(wanted);
            return;
        }
        let (name, wrong) = wanted.asks();
        let extracts = matches!(wanted, Wanted::Extract(..));
        let dialog = cx.new(|cx| {
            let dialog = ArchivePasswordDialog::new(name, wrong, window, cx);
            if extracts {
                dialog
            } else {
                dialog.for_opening()
            }
        });
        if let Wanted::Answer(question) = &wanted {
            let (waiting, asked) = (question.waiting.clone(), dialog.clone());
            cx.spawn_in(window, async move |this, cx| {
                // Nothing is ever sent: it ends when the other side is gone.
                let _ = waiting.recv_async().await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let open = this.dialogs.archive_password.as_ref();
                    if open.is_some_and(|slot| slot.dialog == asked) {
                        this.end_password(None, window, cx);
                    }
                });
            })
            .detach();
        }
        let events = cx.subscribe_in(&dialog, window, Self::on_archive_password);
        self.dialogs.archive_password = Some(ArchivePasswordSlot {
            dialog,
            wanted,
            _events: events,
        });
        cx.notify();
    }

    fn on_archive_password(
        &mut self,
        _: &Entity<ArchivePasswordDialog>,
        event: &ArchivePasswordEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let password = match event {
            ArchivePasswordEvent::Submit(password) => Some(password.clone()),
            ArchivePasswordEvent::Closed => None,
        };
        self.end_password(password, window, cx);
    }

    /// The question on screen is over, with this password or without one: the next one is asked.
    fn end_password(
        &mut self,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.archive_password.take() else {
            return;
        };
        self.focus_active(window, cx);
        if password.is_none() {
            Leaving::start(
                self,
                slot.dialog,
                |this| &mut this.dialogs.password_closing,
                cx,
            );
        }
        match slot.wanted {
            Wanted::Extract(view, ask) => {
                if password.is_some() {
                    view.update(cx, |v, cx| v.extract_with(ask, password, cx));
                }
            }
            Wanted::Answer(question) => {
                let _ = question.reply.send(password);
            }
        }
        // Not for somebody who has stopped waiting meanwhile.
        self.dialogs.password_waiting.retain(|wanted| match wanted {
            Wanted::Extract(..) => true,
            Wanted::Answer(question) => !question.waiting.is_disconnected(),
        });
        if !self.dialogs.password_waiting.is_empty() {
            let next = self.dialogs.password_waiting.remove(0);
            self.want_password(next, window, cx);
        }
        cx.notify();
    }

    /// Asks for the password of `archive` as the active pane's extraction would.
    #[cfg(test)]
    pub(crate) fn ask_password_for_test(
        &mut self,
        archive: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.active_view().clone();
        let ask = PasswordAsk {
            parent: archive
                .parent()
                .map_or_default(std::path::Path::to_path_buf),
            archive,
            here: false,
            wrong: false,
            as_admin: false,
        };
        self.ask_password(&view, &ask, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn archive_password_for_test(&self) -> Option<Entity<ArchivePasswordDialog>> {
        self.dialogs
            .archive_password
            .as_ref()
            .map(|slot| slot.dialog.clone())
    }

    fn on_net_dialog(
        &mut self,
        _: &Entity<NetDialog>,
        event: &NetDialogEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.dialogs.net.take() else {
            return;
        };
        self.focus_active(window, cx);
        match event {
            NetDialogEvent::Closed => {
                Leaving::start(
                    self,
                    slot.dialog.clone(),
                    |this| &mut this.dialogs.net_closing,
                    cx,
                );
            }
            NetDialogEvent::UseSystemDialog => self.system_drive_dialog(true, window, cx),
            NetDialogEvent::Connected { not_remembered } => {
                // Reload the sidebar drives and reopen the path in the tab that asked to log in.
                self.reload_all_places(cx);
                let view = slot
                    .after
                    .as_ref()
                    .map_or_else(|| self.active_view().clone(), |(view, _)| view.clone());
                if let Some((view, path)) = slot.after {
                    // Where shares are mounted as folders (Linux), the address opens in the one
                    // the share has now.
                    let shell = &self.services.shell;
                    let path = match path.to_str().filter(|_| shell.mounts_smb()) {
                        Some(address) => shell.smb_folder(address).unwrap_or(path),
                        None => path,
                    };
                    view.update(cx, |v, cx| {
                        v.navigate(path, arke_core::NavKind::New, cx);
                    });
                }
                // Connected all the same; the error line says what didn't work (after the
                // navigation, which clears it).
                if let Some(code) = *not_remembered {
                    let text = rust_i18n::t!("net.not_remembered", code = code).into_owned();
                    view.update(cx, |v, cx| {
                        v.error = Some(text);
                        cx.notify();
                    });
                }
            }
            NetDialogEvent::RemoteConnected { place, save } => {
                let url = place.url.clone();
                if *save {
                    let place = place.clone();
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(|st| st.save_remote_place(place), cx);
                    });
                } else {
                    // Signed in again: keep the saved location's key file up to date.
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(
                            |st| {
                                if let Some(saved) =
                                    st.remote_places.iter_mut().find(|p| p.url == place.url)
                                {
                                    saved.key_file.clone_from(&place.key_file);
                                }
                            },
                            cx,
                        );
                    });
                }
                // Reopen where sign-in was asked for (that folder, not just the server), or open
                // the new location in the active tab.
                let (view, path) = match slot.after {
                    Some((view, path)) => (view, reopen_path_after_sign_in(path, &place.url)),
                    None => (self.active_view().clone(), url),
                };
                view.update(cx, |v, cx| v.navigate(path, arke_core::NavKind::New, cx));
            }
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn net_dialog_for_test(&self) -> Option<Entity<NetDialog>> {
        self.dialogs.net.as_ref().map(|slot| slot.dialog.clone())
    }
}
