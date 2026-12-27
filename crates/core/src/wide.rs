// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Strings for the Windows API.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;

/// `s` as a NUL-terminated UTF-16 string, for the system's `W` functions (`PCWSTR`). An `s`
/// holding a NUL of its own ends there as far as Windows reads it.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::wide;
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn ends_with_one_nul() {
        assert_eq!(wide("ab"), [u16::from(b'a'), u16::from(b'b'), 0]);
        assert_eq!(wide(""), [0]);
    }

    #[test]
    fn takes_str_os_str_and_paths_alike() {
        let expected: Vec<u16> = r"C:\Ünï 文件".encode_utf16().chain([0]).collect();
        assert_eq!(wide(r"C:\Ünï 文件"), expected);
        assert_eq!(wide(OsStr::new(r"C:\Ünï 文件")), expected);
        assert_eq!(wide(Path::new(r"C:\Ünï 文件")), expected);
        assert_eq!(wide(String::from(r"C:\Ünï 文件")), expected);
    }
}
