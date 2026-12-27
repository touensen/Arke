// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `file://` URIs read back into paths (the other way is `file_manager::file_uri`).

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// The local path of a `file://` URI (`file:///home/a/b%20c`, or `file://localhost/...`), its
/// percent escapes undone byte by byte (a name need not be UTF-8). `None` for any other scheme,
/// a URI naming another host, or one that isn't an absolute path.
pub fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = strip_scheme(uri.trim())?;
    let path = if rest.starts_with('/') {
        rest
    } else {
        // `file://host/path`: only this machine's own name counts.
        let slash = rest.find('/')?;
        if !rest[..slash].eq_ignore_ascii_case("localhost") {
            return None;
        }
        &rest[slash..]
    };
    // A query or a fragment isn't part of a local file's name.
    let path = path.split(['?', '#']).next().unwrap_or(path);
    Some(PathBuf::from(OsString::from_vec(decode(path))))
}

/// What follows `file:` and its two slashes, the scheme in any case.
fn strip_scheme(uri: &str) -> Option<&str> {
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    rest.strip_prefix("//")
}

/// `text` with each `%XX` its byte; a `%` not followed by two hex digits stays as it is.
pub fn decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|b| char::from(*b).to_digit(16));
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(hi), Some(lo)) => {
                out.push(u8::try_from(hi * 16 + lo).unwrap_or(b'%'));
                i += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::path_of_uri;

    #[test]
    fn file_uris_give_their_paths() {
        let at = |uri| path_of_uri(uri);
        assert_eq!(
            at("file:///home/a/b%20c.txt"),
            Some("/home/a/b c.txt".into())
        );
        assert_eq!(at("FILE://localhost/tmp/x"), Some("/tmp/x".into()));
        assert_eq!(
            at("file:///tmp/%E6%96%87%E4%BB%B6"),
            Some(Path::new("/tmp/文件").to_path_buf())
        );
        assert_eq!(at("file:///tmp/100%"), Some("/tmp/100%".into()));
        assert_eq!(at("file:///tmp/a%2Fb"), Some("/tmp/a/b".into()));
    }

    #[test]
    fn other_uris_are_not_local_paths() {
        assert_eq!(path_of_uri("smb://nas/share"), None);
        assert_eq!(path_of_uri("file://nas/share/a"), None);
        assert_eq!(path_of_uri("file:relative"), None);
        assert_eq!(path_of_uri("/just/a/path"), None);
        assert_eq!(path_of_uri(""), None);
    }
}
