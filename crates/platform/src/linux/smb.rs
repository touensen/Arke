// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shared folders (SMB) on Linux, through gvfs: `gio mount smb://server/share` signs in, as a
//! desktop's "Connect to Server" does and without root, and `gvfsd-fuse` then shows the share as a
//! folder of its own, `<gvfs>/smb-share:server=<server>,share=<share>` (with `,user=` and
//! `,domain=` when signed in as someone). Arke lists those folders under Network and opens
//! `\\server\share` in them (#1791, #2214).
//!
//! Needs `gio` and gvfs's SMB backend (`gvfs-backends` on Debian and Ubuntu, `gvfs-smb`
//! elsewhere); without the backend the mount fails and gio says so.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::uri::decode;

/// A share gvfs has mounted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    /// The server, as it was asked for (a name or an address).
    pub server: String,
    /// The share's name.
    pub share: String,
    /// The folder it is shown in.
    pub folder: PathBuf,
}

/// Whether shares can be mounted here: `gio` is installed. Whether its SMB backend is, only a
/// mount tells.
pub fn can_mount() -> bool {
    super::apps::find_program("gio").is_some()
}

/// The shares mounted in `root`, gvfs's folder ([`super::gvfs_devices::gvfs_root`]), in the
/// order of their folders. Reads only that folder's names, never a share: any thread.
pub fn shares(root: &Path) -> Vec<Share> {
    let Ok(read) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<Share> = read
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let (server, share) = server_and_share(name.to_str()?)?;
            Some(Share {
                server,
                share,
                folder: entry.path(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.folder.cmp(&b.folder));
    out
}

/// The folder of `\\server\share` in `root` when it is mounted. Names are matched as Windows
/// does, in any case.
pub fn folder_of(root: &Path, server: &str, share: &str) -> Option<PathBuf> {
    shares(root)
        .into_iter()
        .find(|s| s.server.eq_ignore_ascii_case(server) && s.share.eq_ignore_ascii_case(share))
        .map(|s| s.folder)
}

/// The server and share of a gvfs folder's name (`smb-share:server=nas,share=media,user=bob`);
/// `None` for another kind of mount.
fn server_and_share(name: &str) -> Option<(String, String)> {
    let spec = name.strip_prefix("smb-share:")?;
    let (mut server, mut share) = (None, None);
    for part in spec.split(',') {
        match part.split_once('=') {
            Some(("server", value)) => server = Some(text(value)),
            Some(("share", value)) => share = Some(text(value)),
            _ => {}
        }
    }
    Some((server?, share?))
}

fn text(value: &str) -> String {
    String::from_utf8_lossy(&decode(value)).into_owned()
}

/// `smb://server/share`, each part escaped as a URI's.
fn url(server: &str, share: &str) -> String {
    format!("smb://{}/{}", escape(server), escape(share))
}

/// `part` with what a URI's path can't hold as `%XX`.
fn escape(part: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(part.len());
    for byte in part.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The lines gio is answered with when it asks who signs in: the user, the domain (empty takes
/// gio's default) and the password, in the order it asks. `DOMAIN\user` gives the domain too.
fn answers(user: &str, password: &str) -> String {
    let (domain, user) = match user.split_once('\\') {
        Some((domain, user)) => (domain, user),
        None => ("", user),
    };
    format!("{user}\n{domain}\n{password}\n")
}

/// Mounts `\\server\share`, signed in as `credentials` (the user, `DOMAIN\user` too, and the
/// password) or, without, as gvfs can by itself (a password the keyring keeps, or as a guest).
/// Nothing is done when it is mounted already. The password goes to gio's input, never on its
/// command line. The error is gio's own reason. Waits for the server: background thread.
pub fn mount(
    root: &Path,
    server: &str,
    share: &str,
    credentials: Option<(&str, &str)>,
) -> std::io::Result<PathBuf> {
    if let Some(folder) = folder_of(root, server, share) {
        return Ok(folder);
    }
    let mut child = Command::new("gio")
        .args(["mount", "--", &url(server, share)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    // Closed after this either way: a gio asking again (a wrong password) reads the end and gives
    // up.
    if let Some(mut input) = child.stdin.take()
        && let Some((user, password)) = credentials
    {
        // A gio that asks nothing has closed its input already.
        let _ = input.write_all(answers(user, password).as_bytes());
    }
    let output = child.wait_with_output()?;
    if output.status.success() {
        return folder_of(root, server, share).ok_or_else(|| {
            std::io::Error::other(format!(
                "{} is mounted but not shown in {}",
                url(server, share),
                root.display()
            ))
        });
    }
    Err(std::io::Error::other(reason(&String::from_utf8_lossy(
        &output.stderr,
    ))))
}

/// What gio's error says, without its name and the location:
/// `gio: smb://nas/x/: Failed to mount Windows share: Permission denied` is
/// `Failed to mount Windows share: Permission denied`.
fn reason(stderr: &str) -> String {
    let line = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line = line.strip_prefix("gio: ").unwrap_or(line);
    match line.split_once("smb://") {
        Some((_, rest)) => rest
            .split_once(": ")
            .map_or(line, |(_, why)| why)
            .to_owned(),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{answers, folder_of, reason, server_and_share, shares, url};

    #[test]
    fn gvfs_folders_name_their_share() {
        assert_eq!(
            server_and_share("smb-share:server=nas,share=media"),
            Some(("nas".to_owned(), "media".to_owned()))
        );
        assert_eq!(
            server_and_share("smb-share:domain=WORK,server=192.168.1.5,share=my%20files,user=bob"),
            Some(("192.168.1.5".to_owned(), "my files".to_owned()))
        );
        assert_eq!(server_and_share("mtp:host=Pixel"), None);
        assert_eq!(server_and_share("smb-server:server=nas"), None);
    }

    #[test]
    fn mounted_shares_are_found_in_any_case() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["smb-share:server=nas,share=media", "mtp:host=Pixel"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let found = shares(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(
            folder_of(dir.path(), "NAS", "Media"),
            Some(dir.path().join("smb-share:server=nas,share=media"))
        );
        assert_eq!(folder_of(dir.path(), "nas", "other"), None);
    }

    #[test]
    fn gio_is_asked_and_answered() {
        assert_eq!(url("nas", "my files"), "smb://nas/my%20files");
        assert_eq!(answers("bob", "pw"), "bob\n\npw\n");
        assert_eq!(answers(r"WORK\bob", "pw"), "bob\nWORK\npw\n");
        assert_eq!(
            reason("gio: smb://nas/x/: Failed to mount Windows share: Permission denied\n"),
            "Failed to mount Windows share: Permission denied"
        );
        assert_eq!(
            reason("gio: Location is not mountable"),
            "Location is not mountable"
        );
    }
}
