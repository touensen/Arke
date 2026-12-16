//! Network location dialogs, drawn by Arke in place of the Windows credential prompt and Map
//! Network Drive wizard.
//!
//! Kinds:
//! - **Sign in**: asks for credentials when `\\server\share` won't open.
//! - **Add network location** (sidebar Network "+"): a shared folder with a drive letter (SMB),
//!   or an SFTP or WebDAV server, saved to the sidebar.
//! - **Remote sign-in**: an SFTP or WebDAV location that needs a password, a key passphrase or
//!   a host key confirmation.
//!
//! The password lives only in this dialog's input and the one call that submits it: never logged,
//! never in settings, not copyable. With "Remember" checked it goes to Windows Credential Manager
//! (same as the Windows prompt); Arke stores nothing. Connecting runs in the background and errors
//! are shown in the dialog for another try. SMB connections last for this sign-in only (no
//! "reconnect at sign-in"); the dialog can hand off to the Windows dialog for that.
//!
//! SSH host keys: on the first connection the dialog shows the server's fingerprint and connects
//! only after "Trust and connect". A key that changed since is shown as a warning in the danger
//! color; replacing it takes a separate, explicit click.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::remote::{RemoteUrl, Scheme};
use arke_remote::{HostKey, RemoteError, Remotes};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    SharedString, Subscription, Window, actions, div, prelude::*, svg,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::RemotePlace;
use crate::shell::{NetConnect, Shell};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(net_dialog, [NetDialogCancel]);

const CONTEXT: &str = "NetDialog";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", NetDialogCancel, Some(CONTEXT))]);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NetDialogKind {
    /// Sign in to this share
    Login { share: PathBuf },
    /// Add a network location: map a drive (`letters` are the unused drive letters) or add an
    /// SFTP or WebDAV server
    Map { letters: Vec<char> },
    /// Sign in to an SFTP or WebDAV location (password, passphrase or host key)
    RemoteLogin {
        url: PathBuf,
        key_file: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NetDialogEvent {
    /// Connected. `not_remembered`: "Remember my credentials" was ticked and Windows refused to
    /// save them (its error code).
    Connected { not_remembered: Option<u32> },
    /// Connected to an SFTP or WebDAV server; `save` adds it to the sidebar.
    RemoteConnected { place: RemotePlace, save: bool },
    /// Canceled or closed
    Closed,
    /// Use the Windows "Map network drive" dialog instead
    UseSystemDialog,
}

/// Which kind of location the add dialog is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Protocol {
    Smb,
    Sftp,
    WebDav,
}

/// A host key waiting for the user's decision.
struct PendingKey {
    key: HostKey,
    /// Changed since last time (possible attack), not just new.
    changed: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches of one dialog: key or password, remember, busy, leaving"
)]
pub(crate) struct NetDialog {
    kind: NetDialogKind,
    shell: Arc<dyn Shell>,
    remotes: Arc<Remotes>,
    focus: FocusHandle,
    /// The rows of choices (protocol, drive letter, sign-in method), each one Tab stop whose
    /// arrows pick (#795).
    chip_keys: [FocusHandle; 3],
    folder: Entity<TextInput>,
    host: Entity<TextInput>,
    port: Entity<TextInput>,
    path: Entity<TextInput>,
    key_file: Entity<TextInput>,
    user: Entity<TextInput>,
    password: Entity<TextInput>,
    protocol: Protocol,
    /// SFTP: sign in with a private key file instead of a password.
    use_key: bool,
    letter: Option<char>,
    remember: bool,
    busy: bool,
    /// Cancelled, and fading out until the window drops it.
    leaving: bool,
    error: Option<SharedString>,
    pending_key: Option<PendingKey>,
    /// Origin of a WebDAV server over plain http waiting for the user to allow it.
    pending_insecure: Option<String>,
    /// The location's origin and the other server it sent the sign-in check on to, waiting for
    /// the user to allow it (#381).
    pending_redirect: Option<(String, String)>,
    _inputs: Vec<Subscription>,
}

impl EventEmitter<NetDialogEvent> for NetDialog {}

impl NetDialog {
    pub(crate) fn new(
        kind: NetDialogKind,
        shell: Arc<dyn Shell>,
        remotes: Arc<Remotes>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let folder = cx.new(|cx| TextInput::new(r"\\server\share", cx).key_stop());
        let host = cx.new(|cx| TextInput::new(t!("net.host_hint").to_string(), cx).key_stop());
        let port = cx.new(|cx| TextInput::new("22", cx).key_stop());
        let path = cx.new(|cx| TextInput::new("/", cx).key_stop());
        let key_file = cx.new(|cx| TextInput::new(r"C:\Users\me\.ssh\id_ed25519", cx).key_stop());
        let user = cx.new(|cx| TextInput::new(t!("net.user_hint").to_string(), cx).key_stop());
        let password = cx.new(|cx| {
            let mut input = TextInput::new("", cx).key_stop();
            input.set_masked(true, cx);
            input
        });
        let inputs = [&folder, &host, &port, &path, &key_file, &user, &password]
            .into_iter()
            .map(|input| cx.subscribe_in(input, window, Self::on_input))
            .collect();
        let letter = match &kind {
            // Pick from the end (Z, Y, ...) like Windows does.
            NetDialogKind::Map { letters } => letters.last().copied(),
            _ => None,
        };
        let mut protocol = Protocol::Smb;
        let mut use_key = false;
        if let NetDialogKind::RemoteLogin { url, key_file: key } = &kind
            && let Some(url) = RemoteUrl::from_path(url)
        {
            protocol = if url.scheme == Scheme::Sftp {
                Protocol::Sftp
            } else {
                Protocol::WebDav
            };
            host.update(cx, |i, cx| i.set_text(url.host.clone(), cx));
            port.update(cx, |i, cx| i.set_text(url.port.to_string(), cx));
            path.update(cx, |i, cx| i.set_text(url.path.clone(), cx));
            if let Some(name) = &url.user {
                user.update(cx, |i, cx| i.set_text(name.clone(), cx));
            }
            if let Some(key) = key {
                use_key = true;
                key_file.update(cx, |i, cx| {
                    i.set_text(key.to_string_lossy().into_owned(), cx);
                });
            }
        }
        // Ready to type right away: sign-in focuses the user name (or the password when the user
        // is known), mapping focuses the folder.
        let first = match &kind {
            NetDialogKind::Login { .. } => user.focus_handle(cx),
            NetDialogKind::Map { .. } => folder.focus_handle(cx),
            NetDialogKind::RemoteLogin { .. } if user.read(cx).text().is_empty() => {
                user.focus_handle(cx)
            }
            NetDialogKind::RemoteLogin { .. } => password.focus_handle(cx),
        };
        window.focus(&first, cx);
        Self {
            kind,
            shell,
            remotes,
            focus: cx.focus_handle(),
            chip_keys: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            folder,
            host,
            port,
            path,
            key_file,
            user,
            password,
            protocol,
            use_key,
            letter,
            remember: false,
            busy: false,
            leaving: false,
            error: None,
            pending_key: None,
            pending_insecure: None,
            pending_redirect: None,
            _inputs: inputs,
        }
    }

    /// Enter submits and Esc cancels in the inputs.
    fn on_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.submit(cx),
            InputEvent::Cancel => self.cancel(cx),
            InputEvent::Changed => {
                // Another server or account: a pending host key no longer applies.
                if (input == &self.host || input == &self.port) && self.pending_key.take().is_some()
                {
                    cx.notify();
                }
                if self.error.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        self.clear_password(cx);
        // The window keeps it a moment to fade out (`Workspace::on_net_dialog`).
        self.leaving = true;
        cx.emit(NetDialogEvent::Closed);
    }

    fn clear_password(&mut self, cx: &mut Context<Self>) {
        self.password.update(cx, |input, cx| input.set_text("", cx));
    }

    const fn is_remote(&self) -> bool {
        matches!(self.kind, NetDialogKind::RemoteLogin { .. })
            || matches!(self.protocol, Protocol::Sftp | Protocol::WebDav)
    }

    fn set_protocol(&mut self, protocol: Protocol, window: &mut Window, cx: &mut Context<Self>) {
        if self.protocol == protocol {
            return;
        }
        self.protocol = protocol;
        self.error = None;
        self.pending_key = None;
        let default_port = match protocol {
            Protocol::WebDav => "443",
            _ => "22",
        };
        // Follow the protocol's default port unless the user typed another one.
        let typed = self.port.read(cx).text().trim().to_owned();
        if typed.is_empty() || typed == "22" || typed == "443" {
            self.port
                .update(cx, |i, cx| i.set_text(default_port.to_owned(), cx));
        }
        let first = if protocol == Protocol::Smb {
            self.folder.focus_handle(cx)
        } else {
            self.host.focus_handle(cx)
        };
        window.focus(&first, cx);
        cx.notify();
    }

    /// Target share; `None` if empty or not shaped like a share.
    fn target(&self, cx: &App) -> Option<PathBuf> {
        match &self.kind {
            NetDialogKind::Login { share } => Some(share.clone()),
            NetDialogKind::Map { .. } | NetDialogKind::RemoteLogin { .. } => {
                let text = self.folder.read(cx).committed_text();
                let text = text.trim().trim_matches('"').trim().replace('/', "\\");
                // Needs both a host and a share name.
                let mut parts = text
                    .strip_prefix(r"\\")?
                    .split('\\')
                    .filter(|p| !p.is_empty());
                (parts.next().is_some() && parts.next().is_some()).then(|| PathBuf::from(text))
            }
        }
    }

    /// A whole URL in the Server field wins over the Port and folder fields: its port and path
    /// (empty while the URL doesn't parse), which the form shows dimmed in their place. `None`
    /// when the field holds no URL.
    fn url_in_host(&self, cx: &App) -> Option<(String, String)> {
        let host = self.host.read(cx).committed_text().trim().to_owned();
        host.contains("://").then(|| {
            RemoteUrl::parse_input(&host)
                .map_or_else(Default::default, |url| (url.port.to_string(), url.path))
        })
    }

    /// The remote location from the form, or the message to show.
    fn remote_url(&self, cx: &App) -> Result<RemoteUrl, String> {
        let host = self.host.read(cx).committed_text().trim().to_owned();
        let user = self.user.read(cx).committed_text().trim().to_owned();
        // A whole URL pasted into the host field wins (also the way to use plain http).
        if host.contains("://") {
            let mut url =
                RemoteUrl::parse_input(&host).ok_or_else(|| t!("net.need_host").into_owned())?;
            if url.user.is_none() && !user.is_empty() {
                url.user = Some(user);
            }
            return Ok(url);
        }
        if host.is_empty() {
            return Err(t!("net.need_host").into_owned());
        }
        if self.protocol == Protocol::Sftp && user.is_empty() {
            return Err(t!("net.need_user").into_owned());
        }
        let scheme = match &self.kind {
            // Signing in again keeps the location's own scheme (http on this computer).
            NetDialogKind::RemoteLogin { url, .. } => {
                RemoteUrl::from_path(url).map_or("https", |u| u.scheme.as_str())
            }
            _ if self.protocol == Protocol::Sftp => "sftp",
            _ => "https",
        };
        let port = self.port.read(cx).committed_text().trim().to_owned();
        let path = self.path.read(cx).committed_text().trim().to_owned();
        let authority = if user.is_empty() {
            host
        } else {
            format!("{user}@{host}")
        };
        let port = if port.is_empty() {
            String::new()
        } else {
            format!(":{port}")
        };
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        // Built from parts, so names are literal (no %-decoding).
        RemoteUrl::from_path(std::path::Path::new(&format!(
            "{scheme}://{authority}{port}{path}"
        )))
        .ok_or_else(|| t!("net.bad_address").into_owned())
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.is_remote() {
            self.submit_remote(cx);
            return;
        }
        let Some(share) = self.target(cx) else {
            self.error = Some(t!("net.need_folder").into_owned().into());
            cx.notify();
            return;
        };
        let user = self.user.read(cx).committed_text().trim().to_owned();
        let password = self.password.read(cx).text().to_owned();
        if matches!(self.kind, NetDialogKind::Login { .. }) && user.is_empty() {
            self.error = Some(t!("net.need_user").into_owned().into());
            cx.notify();
            return;
        }
        let request = NetConnect {
            share,
            drive: self.letter,
            // No user name means the current Windows identity.
            credentials: (!user.is_empty()).then_some((user, password)),
            remember: self.remember,
        };
        self.busy = true;
        self.error = None;
        cx.notify();
        let shell = Arc::clone(&self.shell);
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("net-connect", move || {
            let _ = tx.send(shell.net_connect(&request));
        });
        cx.spawn(async move |this, cx| {
            // The reason is shown in the dialog; no reply (thread gone) has none.
            let result = match rx.recv_async().await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(_) => Err(String::new()),
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.clear_password(cx);
                match result {
                    // Connected either way; when Windows wouldn't keep the credentials the window
                    // that receives this says so after it has closed the dialog.
                    Ok(not_remembered) => cx.emit(NetDialogEvent::Connected { not_remembered }),
                    Err(why) => {
                        this.error = Some(
                            if why.is_empty() {
                                t!("net.failed").into_owned()
                            } else {
                                why
                            }
                            .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// SFTP or WebDAV: trusts a confirmed host key, signs in and checks the folder opens, all in
    /// the background.
    #[expect(
        clippy::too_many_lines,
        reason = "one flow: host key, plain-http consent, sign-in and the folder check in order"
    )]
    fn submit_remote(&mut self, cx: &mut Context<Self>) {
        let url = match self.remote_url(cx) {
            Ok(url) => url,
            Err(why) => {
                self.error = Some(why.into());
                cx.notify();
                return;
            }
        };
        let key_file = (self.use_key && url.scheme == Scheme::Sftp)
            .then(|| {
                self.key_file
                    .read(cx)
                    .committed_text()
                    .trim()
                    .trim_matches('"')
                    .to_owned()
            })
            .filter(|k| !k.is_empty())
            .map(PathBuf::from);
        if self.use_key && url.scheme == Scheme::Sftp && key_file.is_none() {
            self.error = Some(t!("net.need_key").into_owned().into());
            cx.notify();
            return;
        }
        let secret = Some(self.password.read(cx).text().to_owned()).filter(|s| !s.is_empty());
        let trust = self
            .pending_key
            .take()
            .filter(|p| p.key.host == arke_remote::known_hosts::host_pattern(&url.host, url.port))
            .map(|p| p.key);
        // The user said "Allow for this location" for exactly this server (editing the address
        // in the meantime asks again).
        let was_allowed = self.remotes.insecure_allowed(&url);
        let newly_allowed = self
            .pending_insecure
            .take()
            .is_some_and(|origin| origin == url.origin());
        if newly_allowed {
            self.remotes.set_insecure_allowed(&url, true);
        }
        // Likewise "Go there" for the other server it was sent on to (#381).
        let redirect = self
            .pending_redirect
            .take()
            .filter(|(origin, _)| *origin == url.origin())
            .map(|(_, server)| server);
        if let Some(server) = &redirect {
            self.remotes.set_redirect_allowed(&url, server, true);
        }
        let remember = self.remember;
        self.busy = true;
        self.error = None;
        cx.notify();
        let remotes = Arc::clone(&self.remotes);
        let (tx, rx) = flume::bounded(1);
        let target = url.clone();
        let key = key_file.clone();
        crate::explorer::spawn_thread("remote-connect", move || {
            if let Some(key) = &trust
                && let Err(err) = remotes.trust(key)
            {
                let _ = tx.send(Err(RemoteError::Local(err)));
                return;
            }
            remotes.set_key_file(&target, key);
            let _ = tx.send(remotes.sign_in(&target, secret, remember));
        });
        let save = matches!(self.kind, NetDialogKind::Map { .. });
        cx.spawn(async move |this, cx| {
            let result = rx
                .recv_async()
                .await
                .unwrap_or_else(|_| Err(RemoteError::Server(t!("net.failed").into_owned())));
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(entry) => {
                        this.clear_password(cx);
                        // Remember the consent only once it led to a working sign-in.
                        if url.scheme == Scheme::Dav && this.remotes.insecure_allowed(&url) {
                            let origin = url.origin();
                            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                                s.update(|st| st.set_insecure_http(&origin, true), cx);
                            });
                        }
                        if let Some(server) = &redirect {
                            crate::remote_shell::allow_redirect(
                                &this.remotes,
                                &url.to_path(),
                                server,
                                cx,
                            );
                        }
                        // A file was named: open the folder it's in.
                        let folder = if entry.is_dir_like() {
                            url.clone()
                        } else {
                            url.parent().unwrap_or_else(|| url.clone())
                        };
                        cx.emit(NetDialogEvent::RemoteConnected {
                            place: RemotePlace {
                                url: folder.to_path(),
                                key_file,
                                other: serde_json::Map::new(),
                            },
                            save,
                        });
                    }
                    Err(RemoteError::HostKeyUnknown(key)) => {
                        this.pending_key = Some(PendingKey {
                            key,
                            changed: false,
                        });
                    }
                    Err(RemoteError::HostKeyChanged(key)) => {
                        this.pending_key = Some(PendingKey { key, changed: true });
                    }
                    Err(RemoteError::Insecure) => {
                        this.pending_insecure = Some(url.origin());
                    }
                    Err(RemoteError::Elsewhere(server)) => {
                        this.pending_redirect = Some((url.origin(), server));
                    }
                    Err(err) => {
                        if newly_allowed && !was_allowed {
                            // Not used: the consent was for a sign-in that did not happen.
                            this.remotes.set_insecure_allowed(&url, false);
                        }
                        if let Some(server) = &redirect {
                            // Nor this one.
                            this.remotes.set_redirect_allowed(&url, server, false);
                        }
                        this.error = Some(err.to_string().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The location the form describes. Kept for tests: it is only seen once it connects, and
    /// the tests have no WebDAV server to connect to.
    #[cfg(test)]
    pub(crate) fn remote_url_for_test(&self, cx: &App) -> Result<RemoteUrl, String> {
        self.remote_url(cx)
    }
}

pub(crate) fn label(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        // Names the field below it for screen readers.
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::label_scope(text.clone()))
        })
        .child(text)
}

/// Input frame (accent border when focused).
pub(crate) fn field(input: &Entity<TextInput>, window: &Window, cx: &App) -> gpui::Div {
    crate::components::field(input, window, cx)
}

/// A field the form ignores (the Server field holds a whole URL): the value that applies, dimmed,
/// in the place of the input, whose own text stays for when the URL goes.
fn locked_field(id: &'static str, text: &str) -> gpui::Div {
    crate::components::field_frame(false)
        .overflow_hidden()
        .text_color(theme::text_disabled())
        .debug_selector(move || id.into())
        // Read as "Port, 8080": the value that applies, under the field's label.
        .child(
            div()
                .id(id)
                .a11y_row_text(text.to_owned().into())
                .truncate()
                .child(text.to_owned()),
        )
}

/// Label above a field.
fn labeled(text: impl Into<SharedString>, input: gpui::Div) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .child(label(text))
        .child(input)
}

/// A row of chips read as one radio group: one Tab stop, where the arrows, Home and End pick the
/// chip before, after, first or last, as in a Windows radio group (#795). `selected` is the chip
/// picked, `pick` picks one.
fn chip_group(
    id: &'static str,
    label: String,
    focus: &FocusHandle,
    (count, selected): (usize, Option<usize>),
    pick: impl Fn(&mut NetDialog, usize, &mut Window, &mut Context<NetDialog>) + 'static,
    cx: &mut Context<NetDialog>,
) -> gpui::Stateful<gpui::Div> {
    use crate::keynav::KeyStop as _;
    div()
        .id(id)
        .a11y(gpui::Role::RadioGroup, label)
        .track_focus(focus)
        .key_stop()
        .on_key_down(
            cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() || count == 0 {
                    return;
                }
                let at = selected.unwrap_or(0);
                let to = match event.keystroke.key.as_str() {
                    "left" | "up" | "right" | "down" if selected.is_none() => 0,
                    "left" | "up" => (at + count - 1) % count,
                    "right" | "down" => (at + 1) % count,
                    "home" => 0,
                    "end" => count - 1,
                    _ => return,
                };
                cx.stop_propagation();
                pick(this, to, window, cx);
                cx.notify();
            }),
        )
        .flex()
        .gap(theme::s_4())
}

/// One choice in a row of chips (drive letters, protocol, sign-in method).
fn chip(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
    on: bool,
) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    div()
        .id(id)
        .a11y(gpui::Role::RadioButton, text.clone())
        .aria_toggled(crate::a11y::toggled(on))
        .h(theme::s_24())
        .px(theme::s_8())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .when(on, |d| {
            d.bg(theme::signal())
                .text_color(theme::on_signal())
                .font_weight(theme::FW_STRONG)
        })
        .when(!on, |d| {
            d.text_color(theme::text_muted())
                .hover(|s| s.bg(theme::wash_strong()))
        })
        .child(text)
}

/// The bold first line of a warning box. In the danger color it starts with an icon, so it
/// doesn't rely on the color alone.
fn warning_title(text: String, danger: bool) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(theme::s_6())
        .font_weight(theme::FW_STRONG)
        .when(danger, |d| {
            d.text_color(theme::danger()).child(
                svg()
                    .path(Icon::Info.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(theme::danger()),
            )
        })
        .child(text)
}

/// A warning's title, read out as it appears: the dialog's button changes with it, and a screen
/// reader user needs to know why before pressing it.
fn warning(id: &'static str, title: String, danger: bool) -> gpui::Stateful<gpui::Div> {
    warning_title(title.clone(), danger)
        .id(id)
        .a11y_live(gpui::Role::Alert, title)
}

/// A warning's muted body text, readable by a screen reader.
fn warning_body(id: &'static str, text: String) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .a11y_text({
            let text = text.clone();
            move || text
        })
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(text)
}

impl NetDialog {
    /// Title, intro line and OK button text.
    fn texts(&self) -> (String, String, String) {
        match &self.kind {
            NetDialogKind::Login { share } => (
                t!("net.login_title").into_owned(),
                t!("net.login_intro", name = share.display()).into_owned(),
                t!("net.login_ok").into_owned(),
            ),
            NetDialogKind::RemoteLogin { url, .. } => {
                let name = RemoteUrl::from_path(url)
                    .map_or_else(|| url.display().to_string(), |u| u.host_port());
                (
                    t!("net.remote_login_title").into_owned(),
                    t!("net.login_intro", name = name).into_owned(),
                    t!("net.login_ok").into_owned(),
                )
            }
            NetDialogKind::Map { .. } if self.is_remote() => (
                t!("net.add_title").into_owned(),
                if self.protocol == Protocol::Sftp {
                    t!("net.sftp_intro").into_owned()
                } else {
                    t!("net.dav_intro").into_owned()
                },
                t!("net.map_ok").into_owned(),
            ),
            NetDialogKind::Map { .. } => (
                t!("net.add_title").into_owned(),
                t!("net.map_intro").into_owned(),
                t!("net.map_ok").into_owned(),
            ),
        }
    }

    fn render_protocols(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const ALL: [Protocol; 3] = [Protocol::Smb, Protocol::Sftp, Protocol::WebDav];
        let selected = ALL.iter().position(|p| *p == self.protocol);
        chip_group(
            "net-protocols",
            t!("net.protocol").into_owned(),
            &self.chip_keys[0],
            (ALL.len(), selected),
            |this, ix, window, cx| this.set_protocol(ALL[ix], window, cx),
            cx,
        )
        .children(
            [
                (Protocol::Smb, t!("net.proto_smb")),
                (Protocol::Sftp, t!("net.proto_sftp")),
                (Protocol::WebDav, t!("net.proto_dav")),
            ]
            .into_iter()
            .enumerate()
            .map(|(ix, (protocol, text))| {
                chip(
                    ("net-proto", ix),
                    text.into_owned(),
                    self.protocol == protocol,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_protocol(protocol, window, cx);
                }))
            }),
        )
    }

    fn render_smb_fields(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let letters = match &self.kind {
            NetDialogKind::Map { letters } => letters.clone(),
            _ => Vec::new(),
        };
        let is_map = matches!(self.kind, NetDialogKind::Map { .. });
        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .when(is_map, |d| {
                d.child(label(t!("net.folder").into_owned()))
                    .child(field(&self.folder, window, cx))
                    .child(label(t!("net.letter").into_owned()))
                    .child(
                        chip_group(
                            "net-letters",
                            t!("net.letter").into_owned(),
                            &self.chip_keys[1],
                            (
                                letters.len(),
                                letters.iter().position(|l| Some(*l) == self.letter),
                            ),
                            {
                                let letters = letters.clone();
                                move |this, ix, _, _| this.letter = letters.get(ix).copied()
                            },
                            cx,
                        )
                        .flex_wrap()
                        .children(letters.into_iter().enumerate().map(|(ix, letter)| {
                            chip(
                                ("net-letter", ix),
                                format!("{letter}:"),
                                self.letter == Some(letter),
                            )
                            .w(crate::theme::scaled_px(34.))
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.letter = Some(letter);
                                    cx.notify();
                                },
                            ))
                        })),
                    )
            })
            .child(label(if is_map {
                t!("net.user_optional").into_owned()
            } else {
                t!("net.user").into_owned()
            }))
            .child(field(&self.user, window, cx))
            .child(label(t!("net.password").into_owned()))
            .child(field(&self.password, window, cx))
    }

    /// "Browse" beside the key file (#1011): the Windows "Open" dialog (in its own process, owned
    /// by this window) on a background thread, opening where the typed file is; the chosen path
    /// goes into the box when it closes.
    fn browse_key_file(&self, window: &Window, cx: &mut Context<Self>) {
        let typed = self
            .key_file
            .read(cx)
            .committed_text()
            .trim()
            .trim_matches('"')
            .to_owned();
        let folder = std::path::Path::new(&typed)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from);
        let request = crate::shell::PickRequest {
            title: t!("net.key_pick_title").into_owned(),
            filter_name: t!("net.key_pick_filter").into_owned(),
            patterns: "*.*".to_owned(),
            folder,
        };
        let shell = Arc::clone(&self.shell);
        let owner = crate::explorer::Explorer::owner_from(window);
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("pick-key-file", move || {
            let _ = tx.send(shell.pick_file(&request, owner));
        });
        cx.spawn(async move |this, cx| match rx.recv_async().await {
            Ok(Ok(Some(path))) => {
                let _ = this.update(cx, |this, cx| {
                    this.key_file.update(cx, |input, cx| {
                        input.set_text(path.to_string_lossy().into_owned(), cx);
                    });
                    cx.notify();
                });
            }
            Ok(Err(err)) => log::warn!("file dialog failed: {err}"),
            _ => {}
        })
        .detach();
    }

    /// SFTP's sign-in method: password or key file.
    fn render_sign_in_with(&self, use_key: bool, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .child(
                div()
                    .mr(theme::s_4())
                    .child(label(t!("net.sign_in_with").into_owned())),
            )
            .child(
                chip_group(
                    "net-auth",
                    t!("net.sign_in_with").into_owned(),
                    &self.chip_keys[2],
                    (2, Some(usize::from(use_key))),
                    |this, ix, _, _| this.use_key = ix == 1,
                    cx,
                )
                .child(
                    chip(
                        "net-auth-password",
                        t!("net.password").into_owned(),
                        !use_key,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.use_key = false;
                        cx.notify();
                    })),
                )
                .child(
                    chip("net-auth-key", t!("net.key_file").into_owned(), use_key).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.use_key = true;
                            cx.notify();
                        }),
                    ),
                ),
            )
    }

    fn render_remote_fields(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let sftp = self.protocol == Protocol::Sftp;
        let login = matches!(self.kind, NetDialogKind::RemoteLogin { .. });
        let use_key = self.use_key && sftp;
        let from_url = self.url_in_host(cx);
        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .when(!login, |d| {
                d.child(
                    div()
                        .flex()
                        .gap(theme::s_8())
                        .child(
                            labeled(t!("net.host").into_owned(), field(&self.host, window, cx))
                                .flex_1(),
                        )
                        .child(
                            labeled(
                                t!("net.port").into_owned(),
                                match &from_url {
                                    Some((port, _)) => locked_field("net-port-locked", port),
                                    None => field(&self.port, window, cx),
                                },
                            )
                            .w(crate::theme::scaled_px(80.)),
                        ),
                )
                .child(labeled(
                    t!("net.remote_path").into_owned(),
                    match &from_url {
                        Some((_, path)) => locked_field("net-path-locked", path),
                        None => field(&self.path, window, cx),
                    },
                ))
            })
            .child(labeled(
                if sftp {
                    t!("net.user").into_owned()
                } else {
                    t!("net.user_dav").into_owned()
                },
                field(&self.user, window, cx),
            ))
            .when(sftp, |d| d.child(self.render_sign_in_with(use_key, cx)))
            .when(use_key, |d| {
                // The box and a button for the file dialog (#1011).
                let browse = crate::components::Button::new(
                    "net-key-browse",
                    t!("settings.browse").into_owned(),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.browse_key_file(window, cx);
                }));
                d.child(labeled(
                    t!("net.key_file").into_owned(),
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(field(&self.key_file, window, cx).flex_1().min_w_0())
                        .child(browse),
                ))
            })
            .child(labeled(
                if use_key {
                    t!("net.passphrase").into_owned()
                } else if sftp {
                    t!("net.password_or_agent").into_owned()
                } else {
                    t!("net.password").into_owned()
                },
                field(&self.password, window, cx),
            ))
    }

    /// Plain http with a password: say what that means before the user allows it.
    fn render_insecure(&self) -> Option<gpui::Div> {
        self.pending_insecure.as_ref()?;
        Some(
            div()
                .p(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .rounded(theme::r_8())
                .bg(theme::danger_surface())
                .child(warning(
                    "net-insecure-title",
                    t!("net.insecure_title").into_owned(),
                    true,
                ))
                .child(warning_body(
                    "net-insecure-body",
                    t!("net.insecure_body").into_owned(),
                )),
        )
    }

    /// Sent on to another server: say where, and that the sign-in stays behind (#381).
    fn render_redirect(&self) -> Option<gpui::Div> {
        let (_, server) = self.pending_redirect.as_ref()?;
        let host = arke_remote::redirect::shown_server(server);
        Some(
            div()
                .p(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .rounded(theme::r_8())
                .bg(theme::wash())
                .child(warning(
                    "net-redirect-title",
                    t!("redirect.title").into_owned(),
                    false,
                ))
                .child(warning_body(
                    "net-redirect-body",
                    t!("redirect.sign_in_body", host = host).into_owned(),
                )),
        )
    }

    /// First connection or changed key: the fingerprint to check.
    fn render_host_key(&self) -> Option<gpui::Div> {
        let pending = self.pending_key.as_ref()?;
        let (title, body) = if pending.changed {
            (
                t!("net.key_changed_title").into_owned(),
                t!("net.key_changed_body", host = pending.key.host.as_str()).into_owned(),
            )
        } else {
            (
                t!("net.key_new_title").into_owned(),
                t!("net.key_new_body").into_owned(),
            )
        };
        let fingerprint = format!("{} {}", pending.key.algorithm, pending.key.fingerprint);
        Some(
            div()
                .p(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .rounded(theme::r_8())
                .when(pending.changed, |d| d.bg(theme::danger_surface()))
                .when(!pending.changed, |d| d.bg(theme::wash()))
                .child(warning("net-key-title", title, pending.changed))
                .child(warning_body("net-key-body", body))
                .child(
                    theme::type_mono(div())
                        .id("net-key-fingerprint")
                        .a11y_text({
                            let fingerprint = fingerprint.clone();
                            move || fingerprint
                        })
                        .child(fingerprint),
                ),
        )
    }
}

impl Render for NetDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::components::{
            Button, Checkbox, Dialog, DialogButtons, DialogWidth, Link, error_line,
        };
        let (title, intro, ok) = self.texts();
        let is_map = matches!(self.kind, NetDialogKind::Map { .. });
        let remote = self.is_remote();
        let (ok, ok_danger) = match &self.pending_key {
            Some(p) if p.changed => (t!("net.key_replace").into_owned(), true),
            Some(_) => (t!("net.key_trust").into_owned(), false),
            None if self.pending_insecure.is_some() => {
                (t!("net.insecure_allow").into_owned(), true)
            }
            None if self.pending_redirect.is_some() => (t!("redirect.go").into_owned(), false),
            None => (ok, false),
        };
        let this = cx.entity().downgrade();
        let buttons = DialogButtons::new(
            Button::new("net-cancel", t!("confirm.cancel").into_owned())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
            Button::new(
                "net-ok",
                if self.busy {
                    t!("net.connecting").into_owned()
                } else {
                    ok
                },
            )
            // While connecting it can't be pressed again (`submit` waits).
            .disabled(self.busy)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
        )
        .danger(ok_danger)
        .when(is_map && !remote, |d| {
            d.child(
                Link::new("net-system-dialog", t!("net.use_system").into_owned())
                    .key_stop()
                    .text_size(theme::fs_12())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.clear_password(cx);
                        cx.emit(NetDialogEvent::UseSystemDialog);
                    })),
            )
        });
        Dialog::new("net-dialog", title)
            .width(DialogWidth::Form)
            .leaving(self.leaving.then(|| "net-dialog-leave".into()))
            .key_context(CONTEXT)
            .focus_scope(&self.focus)
            .on_action(cx.listener(|this, _: &NetDialogCancel, _, cx| this.cancel(cx)))
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.cancel(cx)))
            .when(is_map, |d| d.child(self.render_protocols(cx)))
            .child(div().text_color(theme::text_muted()).child(intro))
            .when(!remote, |d| d.child(self.render_smb_fields(window, cx)))
            .when(remote, |d| d.child(self.render_remote_fields(window, cx)))
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::end_label_scope())
            })
            .child(
                Checkbox::new(
                    "net-remember",
                    t!("net.remember").into_owned(),
                    self.remember,
                )
                .key_stop()
                .on_toggle(move |want, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.remember = want;
                        cx.notify();
                    });
                }),
            )
            .children(self.render_host_key())
            .children(self.render_insecure())
            .children(self.render_redirect())
            // Read out as it appears, so a failed connection is heard and not only seen.
            .children(self.error.clone().map(|error| {
                error_line(error.clone())
                    .id("net-error")
                    .a11y_live(gpui::Role::Alert, error)
            }))
            .buttons(buttons)
    }
}
