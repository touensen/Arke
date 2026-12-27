// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Typing in the path bar: starting and ending the edit, going to what was typed (or running it
//! as a command in the folder), and which text box has the keyboard.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Context, Entity, FocusHandle, Focusable, Window};

use super::{AppEvent, Explorer, FocusPathBar, TypingIn, spawn_thread};
use crate::text_input::{InputEvent, TextInput};

/// What File Explorer is to be given for `typed` when it names one of the shell's own places by
/// prefix (`shell:Downloads`, `::{CLSID}`, `shell:::{CLSID}`) and Arke has no page for it (#504);
/// `None` for anything else, and for the few places Arke does show (Home, the Recycle Bin), which
/// go the way they did.
fn namespace_argument(typed: &str) -> Option<String> {
    let typed = arke_core::path::unquote(typed);
    let lower = typed.to_ascii_lowercase();
    if !(lower.starts_with("shell:") || lower.starts_with("::")) {
        return None;
    }
    match arke_core::takeover::route_argument(typed) {
        arke_core::takeover::Route::Explorer(arg) => Some(arg),
        arke_core::takeover::Route::Arke(_) => None,
    }
}

/// Opens `target` in File Explorer, or tells why not. Background thread.
fn hand_to_explorer(shell: &dyn crate::shell::Shell, target: &str, tx: &flume::Sender<AppEvent>) {
    // A place, not a program: "couldn't open", as for a folder that isn't there.
    if let Err(e) = shell.open_namespace_in_explorer(target) {
        let _ = tx.send(AppEvent::Notice(Err(t!(
            "error.open_failed",
            name = target,
            error = e
        )
        .into_owned())));
    }
}

impl Explorer {
    pub(super) fn on_path_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.confirm_path(window, cx),
            InputEvent::Cancel => self.stop_edit_path(window, cx),
            InputEvent::Changed => self.refresh_suggestions(cx),
        }
    }

    pub(crate) fn focus_path_bar(
        &mut self,
        _: &FocusPathBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_edit_path(window, cx);
    }

    /// Ctrl+L (or F6) on the Home page shown over this pane, whose focus is `home`: edits Home's
    /// path bar (#479). Enter goes where was typed, Esc back to the page.
    pub(crate) fn edit_path_on_home(
        &mut self,
        home: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_bar.home = Some(home);
        self.start_edit_path(window, cx);
    }

    pub(super) fn start_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Home is no folder: its box starts empty rather than with the folder under it.
        let text = self
            .display_path()
            .filter(|_| !self.path_bar.on_home())
            .map_or_default(arke_core::path::shown_text);
        self.path_bar.editing = true;
        self.path_bar.begin_edit(text, cx);
        let focus = self.path_bar.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Click elsewhere (empty title bar, sidebar): end path editing without navigating, and release
    /// filter box focus back to the list, same as clicking the content. The filter text stays.
    /// The path bar or the search box, when the keyboard is in one of them.
    pub(crate) fn typing_in(&self, window: &Window, cx: &App) -> Option<TypingIn> {
        if self.path_bar.editing
            && self
                .path_bar
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            Some(TypingIn::PathBar)
        } else if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            Some(TypingIn::Search)
        } else {
            None
        }
    }

    /// The search panel under the box has the keyboard.
    pub(crate) fn panel_held(&self, window: &Window) -> bool {
        self.panel.focus.is_focused(window)
    }

    /// Something over the list owns Tab: Quick Look, or an open menu or rename.
    pub(crate) const fn list_keeps_tab(&self) -> bool {
        self.quick_look.open || self.context_menu.open.is_some() || self.renaming.is_some()
    }

    pub(crate) fn cancel_path_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.path_bar.editing {
            self.stop_edit_path(window, cx);
        }
        if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    pub(super) fn stop_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.path_bar.editing = false;
        self.clear_suggestions();
        self.path_bar_done(window, cx);
        cx.notify();
    }

    pub(super) fn confirm_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An autocomplete item was picked with the arrow keys: go there.
        if let Some(target) = self.chosen_suggestion() {
            self.stop_edit_path(window, cx);
            self.open_from_path_bar(target, cx);
            return;
        }
        let text = self.path_bar.input.read(cx).text().to_owned();
        self.stop_edit_path(window, cx);
        // Nothing typed on Home: Home stays, as with Esc (the folder under it isn't "here").
        if self.path_bar.on_home() && text.trim().is_empty() {
            return;
        }
        // A shell that can't reach SMB shares says so, instead of trying a path that can't be
        // there (#1791).
        if arke_core::net::is_smb_address(&text) && !self.services.shell.connects_smb() {
            self.error = Some(t!("net.smb_unsupported").into_owned());
            cx.notify();
            return;
        }
        // Where shares are folders the system mounts (Linux), the address opens in its share's
        // folder, or asks to sign in, which mounts it (#2214).
        if arke_core::net::is_smb_address(&text) && self.services.shell.mounts_smb() {
            if let Some(folder) = self.services.shell.smb_folder(&text) {
                self.navigate(folder, arke_core::NavKind::New, cx);
            } else if let Some(share) = arke_core::net::smb_unc(&text) {
                cx.emit(super::ExplorerEvent::NetLogin(PathBuf::from(share)));
            } else {
                self.error = Some(t!("net.need_folder").into_owned());
                cx.notify();
            }
            return;
        }
        if let Some(page) = self.typed_web_page(&text, cx) {
            crate::workspace::update_page::open_url(&page, cx);
            return;
        }
        // Not a path (cmd, powershell, wt, `code .`, ...): run it in the current folder, like
        // Explorer.
        if let Some(command) = self.command_in_path_bar(&text) {
            // `Control Panel\Network and Internet`: the first word has no path character, but
            // the text may be a place of the shell's own, which only the shell can tell (#504).
            if command.contains('\\') && !self.path_bar.on_home() {
                self.run_or_open_namespace(command, cx);
            } else {
                self.run_in_current_folder(command, cx);
            }
            return;
        }
        // A password in a typed address (`ftp://user:password@host`, as File Explorer takes it,
        // #1169) signs in to that server this session and goes no further: the location is the
        // address without it.
        let text = match arke_core::remote::split_password(&text) {
            Some((address, password)) => {
                if let Some(url) = arke_core::remote::RemoteUrl::parse_input(&address) {
                    self.services.remotes.use_typed_password(&url, password);
                }
                // Nor does it stay in the box, or in its Undo.
                self.path_bar
                    .input
                    .update(cx, |input, cx| input.set_text(address.clone(), cx));
                address
            }
            None => text,
        };
        let expanded = self.services.shell.expand_env(&text);
        // `shell:...` and `::{CLSID}`: Explorer's places Arke can't list (#504).
        if let Some(arg) = namespace_argument(&expanded) {
            self.open_namespace(arg, cx);
            return;
        }
        let base = self
            .display_path()
            .map_or_else(|| PathBuf::from("C:\\"), Path::to_path_buf);
        if let Some(mut target) = arke_core::path::resolve_input(&base, &expanded) {
            // `C:\docs\pack.zip\` asks for the archive as a folder, whatever opens the file: the
            // separator says so on the way there (`path::ends_with_separator`).
            if super::enter::typed_as_folder(&expanded, &target) {
                target.push("");
            }
            // A relative path that starts with no name in this folder may be a Control Panel page
            // typed as Explorer shows it (`Control Panel\Network and Internet`): the shell says,
            // off the UI thread, and Explorer opens it (#504). Typing a name that is here, or
            // anything absolute, never asks.
            if self.may_be_namespace_path(&expanded, &target) {
                self.open_namespace_or_folder(expanded, target, cx);
                return;
            }
            // A network location removed from the sidebar comes back when typed (#250).
            if arke_core::net::server_of(&target).is_some() {
                crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.unforget_share(&target), cx);
                });
            }
            // Typed in a pinned tab: it may be a file, which shouldn't get a tab of its own.
            if self.locked_elsewhere(&target) {
                self.locked_nav(target, Vec::new(), cx);
            } else {
                self.open_from_path_bar(target, cx);
            }
        }
    }

    /// The web page the path bar's `text` is the address of, see
    /// [`crate::settings::Settings::web_page`].
    pub(super) fn typed_web_page(&self, text: &str, cx: &mut App) -> Option<String> {
        let settings = &crate::settings::SettingsStore::global(cx).read(cx).settings;
        settings.web_page(text, self.display_path())
    }

    /// Whether `typed` (what the path bar held, variables expanded) is a relative path that starts
    /// with no name in this folder, so only the shell can tell whether it is one of its own places.
    /// Cheap: no shell or disk access. Not on Home or in a pinned tab, where a path goes through
    /// other routes, and never for a remote location or one in an archive.
    fn may_be_namespace_path(&self, typed: &str, target: &Path) -> bool {
        let typed = arke_core::path::unquote(typed);
        let rooted = typed.starts_with(['\\', '/', '.']) || typed.contains(':');
        if rooted
            || self.path_bar.on_home()
            || arke_core::site::off_disk(target)
            || arke_core::net::server_of(target).is_some()
            || self.locked_elsewhere(target)
        {
            return false;
        }
        let first = typed.split(['\\', '/']).next().unwrap_or_default().trim();
        !first.is_empty()
            && !self
                .model
                .as_ref()
                .is_some_and(|m| m.entries.iter().any(|e| e.name.eq_ignore_ascii_case(first)))
    }

    /// Hands a `shell:` or `::{CLSID}` place to File Explorer (#504), off the UI thread.
    fn open_namespace(&mut self, target: String, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("open-namespace", move || {
            hand_to_explorer(shell.as_ref(), &target, &tx);
        });
        cx.notify();
    }

    /// Asks the shell whether `typed` is one of its own places: Explorer shows it then, else
    /// `target` is opened here as it would have been (and fails the same way) (#504).
    fn open_namespace_or_folder(&mut self, typed: String, target: PathBuf, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("open-namespace", move || {
            if shell.is_namespace_path(&typed) {
                hand_to_explorer(shell.as_ref(), &typed, &tx);
            } else {
                let _ = tx.send(AppEvent::OpenFolder(target));
            }
        });
        cx.notify();
    }

    /// The path bar holds a command rather than a path: the first word doesn't look like a path (no
    /// `\`, `/`, `:`, `%`, `~`, no leading `.`) and no subfolder here has that name.
    fn command_in_path_bar(&self, text: &str) -> Option<String> {
        // A path pasted from "Copy as path" comes in quotes; it's still a path.
        let text = arke_core::path::unquote(text);
        let first = text.split_whitespace().next()?;
        // A quoted first word is a full program path with spaces; run it as a command.
        let pathy = !first.starts_with('"')
            && (first.contains(['\\', '/', ':', '%', '~']) || first.starts_with('.'));
        if pathy {
            return None;
        }
        let folder_named = self.model.as_ref().is_some_and(|m| {
            m.entries
                .iter()
                .any(|e| e.is_dir_like() && e.name.eq_ignore_ascii_case(text))
        });
        (!folder_named).then(|| text.to_string())
    }

    /// Asks the shell, off the UI thread, whether `typed` is one of its own places: File Explorer
    /// opens it then, else it runs as a command in this folder.
    fn run_or_open_namespace(&mut self, typed: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("open-namespace", move || {
            if shell.is_namespace_path(&typed) {
                hand_to_explorer(shell.as_ref(), &typed, &tx);
            } else if let Err(e) = shell.run_in(&typed, &dir) {
                let program = typed
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.command_failed",
                    name = program,
                    error = e
                )
                .into_owned())));
            }
        });
        cx.notify();
    }

    fn run_in_current_folder(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("run-command", move || {
            if let Err(e) = shell.run_in(&command, &dir) {
                let program = command
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.command_failed",
                    name = program,
                    error = e
                )
                .into_owned())));
            }
        });
        cx.notify();
    }
}
