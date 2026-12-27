// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Get access permanently" for a folder the user has no permission to open (#1069, #1085).
//!
//! File Explorer opens such a folder with "You don't currently have permission to access this
//! folder. Click Continue to permanently get access to this folder.", and Continue (after the
//! system's permission prompt) adds the user to the folder's permissions for good. Here:
//!
//! - A listing that failed on this computer (not a drive's root, which asks about BitLocker
//!   instead) is asked about in the background ([`Explorer::ask_folder_access`], only on that
//!   error path): whether the folder's permissions refuse the user, and whether it is one of
//!   Windows' own (`arke_platform::windows::folder_access`).
//! - Refused, and not Windows' own: the page that says the folder couldn't be opened (or the
//!   error toast, when it was opened from another folder) offers "Get access permanently…" with
//!   the UAC shield. It runs an elevated copy of Arke that changes the permissions
//!   (`platform/windows/folder_continue.rs`); once done, the folder opens. A "no" at the prompt
//!   changes nothing, and the button stays.
//! - Windows' own (which File Explorer's Continue can't open either): the message says whose the
//!   folder is; nothing is offered.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::NavKind;
use gpui::Context;
use rust_i18n::t;

use super::{AppEvent, ErrorAction, Explorer, short_path, spawn_thread};
use crate::shell::{AccessGrant, FolderAccess, ShellError};

impl Explorer {
    /// Asks in the background how the folder at `path`, which just failed to list, stands; the
    /// answer comes back as [`AppEvent::FolderAccess`]. Nothing for servers, phones and archives.
    pub(super) fn ask_folder_access(&self, path: PathBuf) {
        if arke_core::site::off_disk(&path) {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("folder-access", move || {
            let access = shell.folder_access(&path);
            if access != FolderAccess::NotDenied {
                let _ = tx.send(AppEvent::FolderAccess { path, access });
            }
        });
    }

    /// Whether `path` is what failed and is still said: the page shown for it, or the error toast
    /// naming it (with no other button on it). `Some(true)` for the page.
    fn failure_shown(&self, path: &std::path::Path) -> Option<bool> {
        if self.failed.as_ref().is_some_and(|f| f.path == path) {
            return Some(true);
        }
        // The pane relists the folder it stayed on meanwhile; the toast stays until another
        // folder is opened or it is closed.
        let toast = self
            .error
            .as_ref()
            .is_some_and(|e| e.contains(&short_path(path)));
        let free = match &self.error_action {
            None => true,
            Some(ErrorAction::GetAccess { path: p, .. }) => p == path,
            Some(_) => false,
        };
        (toast && free).then_some(false)
    }

    /// The answer of [`Self::ask_folder_access`]: a folder an administrator can open to the user
    /// gets "Get access permanently…"; one of Windows' own says so instead of the error's words.
    /// Not when another folder was opened meanwhile.
    pub(super) fn folder_access_known(
        &mut self,
        path: PathBuf,
        access: FolderAccess,
        cx: &mut Context<Self>,
    ) {
        if self.failure_shown(&path).is_none() {
            return;
        }
        match access {
            FolderAccess::NotDenied => return,
            FolderAccess::Grantable => {
                self.error_action = Some(ErrorAction::GetAccess {
                    path,
                    asking: false,
                });
            }
            FolderAccess::Protected => self.say_protected(&path),
        }
        cx.notify();
    }

    /// The failure of `path` says Windows doesn't allow opening it, and that File Explorer can't
    /// either; nothing is offered.
    fn say_protected(&mut self, path: &std::path::Path) {
        let why = t!("error.folder_protected").into_owned();
        match self.failure_shown(path) {
            Some(true) => {
                if let Some(failed) = self.failed.as_mut() {
                    failed.reason = why;
                }
            }
            Some(false) => {
                self.error = Some(
                    t!("error.open_failed", name = short_path(path), error = why).into_owned(),
                );
            }
            None => return,
        }
        self.error_action = None;
    }

    /// "Get access permanently…" pressed: the elevated change runs in the background, and its end
    /// comes back as [`AppEvent::AccessAsked`].
    pub(super) fn get_access(&self, path: PathBuf) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("folder-get-access", move || {
            let result = shell.grant_folder_access(&path);
            let _ = tx.send(AppEvent::AccessAsked { path, result });
        });
    }

    /// How "Get access permanently" ended: granted, the folder opens; a "no" at the prompt leaves
    /// the button to be pressed again; refused as one of Windows' own, it says so; a failure is
    /// reported, and the button stays.
    pub(super) fn access_asked(
        &mut self,
        path: PathBuf,
        result: Result<AccessGrant, ShellError>,
        cx: &mut Context<Self>,
    ) {
        let waiting = matches!(
            &self.error_action,
            Some(ErrorAction::GetAccess { path: p, .. }) if *p == path
        );
        match result {
            // Opened only while it is still what the pane asks about, not after it went elsewhere.
            Ok(AccessGrant::Granted) if waiting => {
                self.error = None;
                self.error_action = None;
                let kind = if self.current_path() == Some(path.as_path()) {
                    NavKind::Refresh
                } else {
                    NavKind::New
                };
                self.navigate(path, kind, cx);
            }
            Ok(AccessGrant::Granted) => {}
            Ok(AccessGrant::Declined) => {
                if waiting {
                    self.error_action = Some(ErrorAction::GetAccess {
                        path,
                        asking: false,
                    });
                    self.notice.text = Some(t!("elevate.not_approved").into_owned());
                }
            }
            Ok(AccessGrant::Protected) => self.say_protected(&path),
            Err(err) => {
                if waiting {
                    self.error_action = Some(ErrorAction::GetAccess {
                        path: path.clone(),
                        asking: false,
                    });
                }
                self.error = Some(
                    t!(
                        "error.get_access_failed",
                        name = short_path(&path),
                        error = err
                    )
                    .into_owned(),
                );
            }
        }
        cx.notify();
    }
}
