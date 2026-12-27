// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows folder shortcut (`desktop.ini` + `target.lnk`) detection.

use std::borrow::Cow;

/// Shell class ID used by Windows Explorer for folder shortcuts (`NetHood`, links).
const FOLDER_SHORTCUT_CLSID: &str = "{0AFACED1-E828-11D1-9187-B532F1E9575D}";

/// [`marker`] of `desktop.ini` and of `target.lnk`: both are in a folder shortcut.
pub const BOTH_MARKERS: u8 = 0b11;

/// The bit a folder shortcut's file named `name` sets: 1 for `desktop.ini`, 2 for `target.lnk`,
/// 0 for any other name. Pure; costs a length check for most names.
#[must_use]
pub fn marker(name: &str) -> u8 {
    if name.eq_ignore_ascii_case("desktop.ini") {
        1
    } else if name.eq_ignore_ascii_case("target.lnk") {
        2
    } else {
        0
    }
}

/// Whether the text of a `desktop.ini` marks a Windows folder shortcut.
#[must_use]
pub fn is_folder_shortcut_ini(ini: &str) -> bool {
    let mut in_shell_class_info = false;
    for raw in ini.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_shell_class_info = line[1..line.len() - 1]
                .trim()
                .eq_ignore_ascii_case(".ShellClassInfo");
            continue;
        }
        if !in_shell_class_info {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("CLSID2")
        {
            return value.trim().eq_ignore_ascii_case(FOLDER_SHORTCUT_CLSID);
        }
    }
    false
}

/// Whether raw `desktop.ini` bytes mark a Windows folder shortcut.
#[must_use]
pub fn is_folder_shortcut_bytes(bytes: &[u8]) -> bool {
    is_folder_shortcut_ini(&decode_ini(bytes))
}

fn decode_ini(bytes: &[u8]) -> Cow<'_, str> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        return Cow::Owned(String::from_utf16_lossy(&units));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect();
        return Cow::Owned(String::from_utf16_lossy(&units));
    }
    String::from_utf8_lossy(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_standard_folder_shortcut_crlf() {
        let ini =
            "[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n";
        assert!(is_folder_shortcut_ini(ini));
    }

    #[test]
    fn detects_case_insensitive_clsid_section_and_key() {
        let ini = "\n  [.shellclassinfo]  \n  clsid2 = {0afaced1-e828-11d1-9187-b532f1e9575d} \n";
        assert!(is_folder_shortcut_ini(ini));
    }

    #[test]
    fn missing_clsid2_is_false() {
        let ini = "[.ShellClassInfo]\r\nFlags=2\r\nLocalizedResourceName=@shell32.dll,-1\r\n";
        assert!(!is_folder_shortcut_ini(ini));
    }

    #[test]
    fn wrong_clsid2_or_wrong_section_is_false() {
        let wrong_clsid = "[.ShellClassInfo]\r\nCLSID2={11111111-1111-1111-1111-111111111111}\r\n";
        assert!(!is_folder_shortcut_ini(wrong_clsid));

        let wrong_section = "[ViewState]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\n";
        assert!(!is_folder_shortcut_ini(wrong_section));
    }

    #[test]
    fn detects_utf16le_bom_bytes() {
        let text =
            "[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(is_folder_shortcut_bytes(&bytes));
    }
}
