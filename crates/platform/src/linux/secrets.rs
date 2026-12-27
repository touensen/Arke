// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Remembered passwords: the desktop's keyring through the Secret Service D-Bus API (GNOME
//! Keyring, KWallet, KeePassXC), Linux's counterpart of Windows' Credential Manager. Written only
//! when the user ticks "Remember"; never in settings or any file of Arke's.
//!
//! One item per server and user in the default keyring, labelled `Arke: <host>`, with the
//! attributes `xdg:schema` ([`SCHEMA`]), `server` and `user`, which libsecret's tools (`secret-tool
//! search server nas`) and Seahorse show. Without a keyring nothing is remembered and nothing
//! fails: [`SecretService`] logs and answers as if nothing were saved.
//!
//! A locked keyring asks the user to unlock it, in the keyring's own dialog; a dismissed dialog
//! isn't shown again until Arke restarts. The secret travels to and from the keyring in the API's
//! `plain` session over the user's session bus, as most clients send it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::remote::RemoteUrl;
use arke_remote::creds::SecretStore;
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
const PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";
const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
/// The keyring new items go to.
const DEFAULT_COLLECTION: &str = "/org/freedesktop/secrets/aliases/default";

/// The schema Arke's items are marked with, as libsecret names schemas.
pub const SCHEMA: &str = "io.github.koimsurai.Arke.Password";

/// How long the keyring's unlock dialog waits for the user.
const PROMPT_WAIT: Duration = Duration::from_mins(2);

/// The user dismissed the keyring's unlock dialog: it isn't shown again.
static DISMISSED: AtomicBool = AtomicBool::new(false);

/// A secret as the API carries it: the session, its parameters (none for `plain`), the value and
/// its content type.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

/// The desktop's keyring. Every call talks to it over D-Bus and may wait for the user to unlock
/// it: not on the UI thread.
pub struct SecretService;

impl SecretStore for SecretService {
    fn load(&self, url: &RemoteUrl) -> Option<String> {
        let user = url.user.as_deref()?;
        match load(&url.host, user) {
            Ok(secret) => secret,
            Err(err) => {
                log::info!("keyring: no saved password read for {}: {err}", url.host);
                None
            }
        }
    }

    fn save(&self, url: &RemoteUrl, secret: &str) {
        let Some(user) = url.user.as_deref() else {
            return;
        };
        if let Err(err) = save(&url.host, user, secret) {
            log::warn!("keyring did not save the password for {}: {err}", url.host);
        }
    }

    fn forget(&self, url: &RemoteUrl) {
        let Some(user) = url.user.as_deref() else {
            return;
        };
        if let Err(err) = forget(&url.host, user) {
            log::warn!(
                "keyring did not delete the password for {}: {err}",
                url.host
            );
        }
    }
}

/// The attributes Arke's item for `host` and `user` has.
fn attributes<'a>(host: &'a str, user: &'a str) -> HashMap<&'static str, &'a str> {
    HashMap::from([("xdg:schema", SCHEMA), ("server", host), ("user", user)])
}

/// The item's label, as the keyring's manager lists it.
fn label(host: &str) -> String {
    format!("Arke: {host}")
}

/// A `plain` session with the keyring, closed when dropped.
struct Session {
    bus: Connection,
    path: OwnedObjectPath,
}

impl Session {
    fn open() -> zbus::Result<Self> {
        let bus = Connection::session()?;
        let reply = bus.call_method(
            Some(SERVICE),
            SERVICE_PATH,
            Some(SERVICE_IFACE),
            "OpenSession",
            &("plain", Value::from("")),
        )?;
        let (_, path): (OwnedValue, OwnedObjectPath) = reply.body().deserialize()?;
        Ok(Self { bus, path })
    }

    /// Arke's items for `host` and `user`, unlocked when they can be (the user may be asked);
    /// the locked ones are left out.
    fn find(&self, host: &str, user: &str) -> zbus::Result<Vec<OwnedObjectPath>> {
        let reply = self.bus.call_method(
            Some(SERVICE),
            SERVICE_PATH,
            Some(SERVICE_IFACE),
            "SearchItems",
            &(attributes(host, user),),
        )?;
        let (mut unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            reply.body().deserialize()?;
        if !locked.is_empty() {
            unlocked.extend(self.unlock(&locked)?);
        }
        Ok(unlocked)
    }

    /// Unlocks `objects`, asking the user when the keyring wants to; the ones that are unlocked
    /// after.
    fn unlock(&self, objects: &[OwnedObjectPath]) -> zbus::Result<Vec<OwnedObjectPath>> {
        let reply = self.bus.call_method(
            Some(SERVICE),
            SERVICE_PATH,
            Some(SERVICE_IFACE),
            "Unlock",
            &(objects,),
        )?;
        let (mut unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
            reply.body().deserialize()?;
        if let Some(result) = self.prompt(&prompt)? {
            unlocked.extend(Vec::<OwnedObjectPath>::try_from(result).unwrap_or_default());
        }
        Ok(unlocked)
    }

    /// Shows the keyring's dialog `prompt` (none when it is `/`) and waits for the user: its
    /// result, `None` when there was no dialog or the user dismissed it.
    fn prompt(&self, prompt: &ObjectPath<'_>) -> zbus::Result<Option<OwnedValue>> {
        if prompt.as_str() == "/" {
            return Ok(None);
        }
        if DISMISSED.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // Listened for before the dialog shows, so a quick answer isn't missed.
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .interface(PROMPT_IFACE)?
            .member("Completed")?
            .path(prompt.to_owned())?
            .build();
        let answers = MessageIterator::for_match_rule(rule, &self.bus, None)?;
        let (tx, rx) = flume::bounded(1);
        std::thread::Builder::new()
            .name("keyring-prompt".into())
            // Ends with the answer: `Dismiss` below gives one when the user never does.
            .spawn(move || {
                let mut answers = answers;
                if let Some(message) = answers.next() {
                    let answer =
                        message.and_then(|m| m.body().deserialize::<(bool, OwnedValue)>());
                    let _ = tx.send(answer);
                }
            })
            .map_err(|e| zbus::Error::Failure(e.to_string()))?;
        // No window id: the keyring can't be told Arke's on every display server.
        self.bus
            .call_method(Some(SERVICE), prompt, Some(PROMPT_IFACE), "Prompt", &("",))?;
        match rx.recv_timeout(PROMPT_WAIT) {
            Ok(Ok((false, result))) => Ok(Some(result)),
            Ok(Ok((true, _))) => {
                log::info!("keyring: the user dismissed the unlock dialog");
                DISMISSED.store(true, Ordering::Relaxed);
                Ok(None)
            }
            Ok(Err(err)) => Err(err),
            Err(_) => {
                let _ =
                    self.bus
                        .call_method(Some(SERVICE), prompt, Some(PROMPT_IFACE), "Dismiss", &());
                Err(zbus::Error::Failure(
                    "the unlock dialog got no answer".into(),
                ))
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self
            .bus
            .call_method(Some(SERVICE), &self.path, Some(SESSION_IFACE), "Close", &());
    }
}

/// The password saved for `user` on `host`, `None` when there is none.
fn load(host: &str, user: &str) -> zbus::Result<Option<String>> {
    let session = Session::open()?;
    let items = session.find(host, user)?;
    if items.is_empty() {
        return Ok(None);
    }
    let reply = session.bus.call_method(
        Some(SERVICE),
        SERVICE_PATH,
        Some(SERVICE_IFACE),
        "GetSecrets",
        &(&items, &session.path),
    )?;
    let mut secrets: HashMap<OwnedObjectPath, Secret> = reply.body().deserialize()?;
    // The first item searched for that has one, as the search ordered them.
    let found = items
        .iter()
        .find_map(|item| secrets.get(item))
        .map(|(_, _, value, _)| String::from_utf8(value.clone()).ok());
    for (_, _, value, _) in secrets.values_mut() {
        value.fill(0);
    }
    Ok(found.flatten())
}

/// Saves `secret` as the password for `user` on `host` in the default keyring, over the one saved
/// before.
fn save(host: &str, user: &str, secret: &str) -> zbus::Result<()> {
    let session = Session::open()?;
    let properties: HashMap<&str, Value<'_>> = HashMap::from([
        (
            "org.freedesktop.Secret.Item.Label",
            Value::from(label(host)),
        ),
        (
            "org.freedesktop.Secret.Item.Attributes",
            Value::from(attributes(host, user)),
        ),
    ]);
    let mut value = secret.as_bytes().to_vec();
    let secret: Secret = (
        session.path.clone(),
        Vec::new(),
        value.clone(),
        "text/plain; charset=utf8".to_owned(),
    );
    value.fill(0);
    let create = || {
        session.bus.call_method(
            Some(SERVICE),
            DEFAULT_COLLECTION,
            Some(COLLECTION_IFACE),
            "CreateItem",
            &(&properties, &secret, true),
        )
    };
    let reply = create()?;
    let (item, prompt): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize()?;
    // A locked keyring: the dialog unlocks it and makes the item, or the user said no.
    if item.as_str() == "/" && session.prompt(&prompt)?.is_none() {
        return Err(zbus::Error::Failure("the keyring stayed locked".into()));
    }
    let (_, _, mut sent, _) = secret;
    sent.fill(0);
    Ok(())
}

/// Deletes the password saved for `user` on `host`.
fn forget(host: &str, user: &str) -> zbus::Result<()> {
    let session = Session::open()?;
    for item in session.find(host, user)? {
        let reply =
            session
                .bus
                .call_method(Some(SERVICE), &item, Some(ITEM_IFACE), "Delete", &())?;
        let prompt: OwnedObjectPath = reply.body().deserialize()?;
        session.prompt(&prompt)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_marked_as_arke_s_for_the_server_and_user() {
        let attributes = attributes("nas.local", "me");
        assert_eq!(attributes.get("xdg:schema"), Some(&SCHEMA));
        assert_eq!(attributes.get("server"), Some(&"nas.local"));
        assert_eq!(attributes.get("user"), Some(&"me"));
        assert_eq!(attributes.len(), 3);
        assert_eq!(label("nas.local"), "Arke: nas.local");
    }

    /// Against a real keyring: run alone on a session bus of its own with an unlocked keyring
    /// (`dbus-run-session`, then `gnome-keyring-daemon --unlock --components=secrets` under a
    /// throwaway `HOME` and `XDG_RUNTIME_DIR`), never the desktop's.
    #[test]
    #[ignore = "needs a throwaway Secret Service on the session bus"]
    fn a_password_is_saved_read_replaced_and_forgotten() {
        let store = SecretService;
        let url = |user: &str| {
            RemoteUrl::parse_input(&format!("sftp://{user}@arke-test.invalid/home")).unwrap()
        };
        let me = url("me");
        store.forget(&me);
        assert_eq!(store.load(&me), None);
        store.save(&me, "first pässword");
        assert_eq!(store.load(&me).as_deref(), Some("first pässword"));
        // Saved again: replaced, not added.
        store.save(&me, "second");
        assert_eq!(store.load(&me).as_deref(), Some("second"));
        // Another user on the same server has none.
        assert_eq!(store.load(&url("you")), None);
        store.forget(&me);
        assert_eq!(store.load(&me), None);
    }
}
