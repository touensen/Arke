// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The desktop's "Open" dialog, through the XDG desktop portal's `FileChooser`: the same dialog
//! GNOME, KDE and the rest give every program, whatever toolkit it has.
//!
//! The portal answers a call at once with the path of a request object, and the user's choice
//! later, as that object's `Response` signal. The signal is listened for before the call, so a
//! quick answer isn't missed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{Array, OwnedObjectPath, OwnedValue, Signature, Structure, Type, Value};

use super::uri::path_of_uri;

pub(super) const PORTAL: &str = "org.freedesktop.portal.Desktop";
pub(super) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// What the dialog asks for.
pub struct Request<'a> {
    /// A folder is asked for, not a file.
    pub folders: bool,
    /// The dialog's title.
    pub title: &'a str,
    /// The name of the one file type filter ("Images").
    pub filter_name: &'a str,
    /// The filter's patterns, separated by `;` (`*.png;*.jpg`); none for every file.
    pub patterns: &'a str,
    /// The folder the dialog opens in.
    pub folder: Option<&'a Path>,
}

/// Shows the dialog and waits for the user: the file chosen, `None` when they cancelled it. Blocks
/// until it closes: a background thread. Fails when there is no portal, or it can't show the
/// dialog.
pub fn pick(request: &Request<'_>) -> std::io::Result<Option<PathBuf>> {
    pick_on_bus(request).map_err(std::io::Error::other)
}

fn pick_on_bus(request: &Request<'_>) -> zbus::Result<Option<PathBuf>> {
    let answer = ask(|bus, token| {
        let options = options(request, token)?;
        bus.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(CHOOSER),
            "OpenFile",
            // No parent window: the portal can't be told one on every display server.
            &("", request.title, options),
        )
    })?;
    // 0: chosen. 1: the user closed the dialog; anything else: it ended some other way.
    Ok(answer.and_then(|(code, results)| if code == 0 { chosen(&results) } else { None }))
}

/// What a portal request answers with: the code (0 done, 1 the user closed its dialog, 2 it ended
/// some other way) and its results.
pub(super) type Answer = (u32, HashMap<String, OwnedValue>);

/// Makes a call to the portal that shows a dialog (`call` makes it, given the session bus and the
/// token that names the request), and waits for the user: the answer of the request it returns,
/// `None` when the bus ended before it came. Every portal dialog goes through here, so the
/// signal is listened for before the call, whatever it asks.
pub(super) fn ask(
    call: impl FnOnce(&Connection, &str) -> zbus::Result<zbus::Message>,
) -> zbus::Result<Option<Answer>> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let bus = Connection::session()?;
    let token = format!(
        "arke_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    // Any request's answer from the portal; the one for ours is told by its path below.
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(REQUEST)?
        .member("Response")?
        .build();
    let answers = MessageIterator::for_match_rule(rule, &bus, None)?;

    let reply = call(&bus, &token)?;
    let handle: OwnedObjectPath = reply.body().deserialize()?;

    for message in answers {
        let message = message?;
        let header = message.header();
        if header.path().map(zbus::zvariant::ObjectPath::as_str) != Some(handle.as_str()) {
            continue;
        }
        return Ok(Some(message.body().deserialize()?));
    }
    Ok(None)
}

/// The dialog's options: the filter, the folder, and the token that names its request.
fn options(
    request: &Request<'_>,
    token: &str,
) -> zbus::Result<HashMap<&'static str, Value<'static>>> {
    let mut options: HashMap<&'static str, Value<'static>> = HashMap::new();
    options.insert("handle_token", Value::from(token.to_owned()));
    options.insert("multiple", Value::from(false));
    options.insert("modal", Value::from(true));
    options.insert("directory", Value::from(request.folders));
    let globs = globs(request.patterns);
    if !globs.is_empty() && !request.folders {
        let item = <(String, Vec<(u32, String)>) as Type>::SIGNATURE.clone();
        let mut filters = Array::new(&item);
        filters.append(Value::Structure(filter(request.filter_name, &globs)?))?;
        options.insert("filters", Value::Array(filters));
    }
    if let Some(folder) = request.folder {
        // A file name is bytes, with a NUL at the end.
        let mut bytes = std::os::unix::ffi::OsStrExt::as_bytes(folder.as_os_str()).to_vec();
        bytes.push(0);
        options.insert("current_folder", Value::Array(Array::from(bytes)));
    }
    Ok(options)
}

/// One filter, `(name, [(0, glob)])`: 0 says the text is a glob, not a MIME type.
fn filter(name: &str, globs: &[String]) -> zbus::Result<Structure<'static>> {
    let item: Signature = <(u32, String) as Type>::SIGNATURE.clone();
    let mut list = Array::new(&item);
    for glob in globs {
        list.append(Value::Structure(Structure::from((0u32, glob.clone()))))?;
    }
    Ok(Structure::from((name.to_owned(), list)))
}

/// The patterns of Windows' dialog (`*.png;*.jpg`) as the portal wants them: each once, and in
/// capitals as well, for the portal's globs tell the case apart (`*.PNG`).
pub(super) fn globs(patterns: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for pattern in patterns.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        for glob in [pattern.to_owned(), pattern.to_uppercase()] {
            if !out.contains(&glob) {
                out.push(glob);
            }
        }
    }
    out
}

/// The first file of the answer's `uris`.
fn chosen(results: &HashMap<String, OwnedValue>) -> Option<PathBuf> {
    let Value::Array(uris) = &**results.get("uris")? else {
        return None;
    };
    uris.inner().iter().find_map(|uri| match uri {
        Value::Str(s) => path_of_uri(s.as_str()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::globs;

    #[test]
    fn patterns_become_globs_in_both_cases_once_each() {
        assert_eq!(
            globs("*.png; *.jpg;;*.PNG"),
            ["*.png", "*.PNG", "*.jpg", "*.JPG"]
        );
        assert_eq!(globs("*"), ["*"]);
        assert!(globs("").is_empty());
        assert!(globs(" ; ").is_empty());
    }
}
