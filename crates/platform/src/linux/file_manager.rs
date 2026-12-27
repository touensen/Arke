// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The desktop's file manager, asked over the session bus to show folders and items: the
//! `org.freedesktop.FileManager1` interface, which GNOME Files, Dolphin, Nemo, Caja and Thunar
//! answer (the bus starts the one that is installed when none runs).

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use zbus::blocking::Connection;

const NAME: &str = "org.freedesktop.FileManager1";
const OBJECT: &str = "/org/freedesktop/FileManager1";

/// Opens each of `folders` in the file manager. Asks the session bus: not for the UI thread.
pub fn show_folders(folders: &[PathBuf]) -> zbus::Result<()> {
    call("ShowFolders", folders)
}

/// Shows each of `items` in its folder in the file manager, selected. Asks the session bus: not
/// for the UI thread.
pub fn show_items(items: &[PathBuf]) -> zbus::Result<()> {
    call("ShowItems", items)
}

fn call(method: &str, paths: &[PathBuf]) -> zbus::Result<()> {
    let bus = Connection::session()?;
    let uris: Vec<String> = paths.iter().map(|p| file_uri(p)).collect();
    // No startup notification id: the file manager's window is raised by its own means.
    bus.call_method(Some(NAME), OBJECT, Some(NAME), method, &(uris, ""))?;
    Ok(())
}

/// The `file://` URI of the absolute path `path`, its bytes percent-encoded but for the ones a
/// path segment may hold as they are (RFC 3986), `/` included.
pub fn file_uri(path: &Path) -> String {
    const KEPT: &[u8] = b"-._~!$&'()*+,;=:@/";
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || KEPT.contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_encode_what_a_path_segment_cannot_hold() {
        assert_eq!(file_uri(Path::new("/home/a/b.txt")), "file:///home/a/b.txt");
        assert_eq!(
            file_uri(Path::new("/tmp/a b/#1%/文件")),
            "file:///tmp/a%20b/%231%25/%E6%96%87%E4%BB%B6"
        );
        assert_eq!(file_uri(Path::new("/x/(1)+y@z")), "file:///x/(1)+y@z");
        // Bytes that aren't UTF-8 too.
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/p/\xff"));
        assert_eq!(file_uri(odd), "file:///p/%FF");
    }
}
