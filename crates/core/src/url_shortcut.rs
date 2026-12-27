// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Internet shortcuts (`.url` files): the icon one names. Windows reads `IconFile` and `IconIndex`
//! from the `[InternetShortcut]` section for the icon of the shortcut (Steam's game shortcuts
//! point at an `.ico` it keeps), so Arke does the same. Pure: no file is read here.

/// The icon a `.url` file names: the file as written (environment variables not expanded, a
/// relative name relative to the shortcut's folder) and the index in it (negative: a resource id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlIcon {
    /// `IconFile` as written.
    pub file: String,
    /// `IconIndex`, 0 when missing.
    pub index: i32,
}

/// The icon the bytes of a `.url` file name. The file may be UTF-8 (with or without a byte order
/// mark), UTF-16 (which Windows sometimes writes) or in the ANSI code page, which `legacy` decodes.
/// `None` for no icon, or for data that isn't text.
pub fn icon_of(bytes: &[u8], legacy: &dyn Fn(&[u8]) -> String) -> Option<UrlIcon> {
    let (text, _) = arke_formats::text::decode_text(bytes, legacy)?;
    icon_in(&text)
}

/// The icon the `[InternetShortcut]` section of `text` names: `IconFile=file` and `IconIndex=n`
/// (0 when missing or not a number). Section and key names are matched in any case, a value may
/// be quoted, the first of a key counts, and `;` starts a comment line.
pub fn icon_in(text: &str) -> Option<UrlIcon> {
    let mut in_section = false;
    let (mut file, mut index) = (None, None);
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = section.trim().eq_ignore_ascii_case("InternetShortcut");
            continue;
        }
        if !in_section || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.eq_ignore_ascii_case("IconFile") {
            file.get_or_insert(value);
        } else if key.eq_ignore_ascii_case("IconIndex") {
            index.get_or_insert(value);
        }
    }
    let file = file?.trim_matches('"').trim();
    (!file.is_empty()).then(|| UrlIcon {
        file: file.to_owned(),
        index: index
            .and_then(|i| i.trim_matches('"').trim().parse().ok())
            .unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lossy(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with what icon_in returns"
    )]
    fn icon(file: &str, index: i32) -> Option<UrlIcon> {
        Some(UrlIcon {
            file: file.to_owned(),
            index,
        })
    }

    #[test]
    fn steam_shortcut() {
        let text = "[InternetShortcut]\r\nURL=steam://rungameid/730\r\n\
                    IconFile=C:\\Games\\Steam\\steam\\games\\abc123.ico\r\n";
        assert_eq!(
            icon_in(text),
            icon(r"C:\Games\Steam\steam\games\abc123.ico", 0)
        );
    }

    #[test]
    fn index_and_environment_variables_are_kept_as_written() {
        let text = "[InternetShortcut]\nURL=https://a.example/\nIconIndex=-5\n\
                    IconFile=%SystemRoot%\\system32\\shell32.dll\n";
        assert_eq!(
            icon_in(text),
            icon(r"%SystemRoot%\system32\shell32.dll", -5)
        );
        assert_eq!(
            icon_in("[InternetShortcut]\nIconFile=a.ico\nIconIndex=x\n"),
            icon("a.ico", 0)
        );
    }

    #[test]
    fn sections_and_keys_match_in_any_case_and_only_that_section() {
        assert_eq!(
            icon_in("[internetshortcut]\niconfile = \"D:\\my icons\\a.ico\" \nICONINDEX = 2\n"),
            icon(r"D:\my icons\a.ico", 2)
        );
        // Another section's `IconFile` isn't the shortcut's.
        assert_eq!(
            icon_in("[Other]\nIconFile=x.ico\n[InternetShortcut]\nURL=http://a/\n"),
            None
        );
        // The first one counts, a comment doesn't.
        assert_eq!(
            icon_in("[InternetShortcut]\n;IconFile=no.ico\nIconFile=a.ico\nIconFile=b.ico\n"),
            icon("a.ico", 0)
        );
        assert_eq!(icon_in("[InternetShortcut]\nIconFile=\n"), None);
        assert_eq!(icon_in(""), None);
    }

    #[test]
    fn relative_names_stay_relative() {
        assert_eq!(
            icon_in("[InternetShortcut]\nIconFile=icons\\a.ico\n"),
            icon(r"icons\a.ico", 0)
        );
    }

    #[test]
    fn byte_order_marks_and_utf16() {
        let text = "[InternetShortcut]\r\nURL=https://a/\r\nIconFile=C:\\图标\\a.ico\r\n";
        let want = icon(r"C:\图标\a.ico", 0);
        assert_eq!(icon_of(text.as_bytes(), &lossy), want);
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(text.as_bytes());
        assert_eq!(icon_of(&bom, &lossy), want);
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(icon_of(&le, &lossy), want);
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(icon_of(&be, &lossy), want);
        // A stray byte order mark left at the start of the text doesn't hide the first section.
        assert_eq!(icon_in(&format!("\u{FEFF}{text}")), want);
    }

    #[test]
    fn data_that_isnt_text_names_nothing() {
        assert_eq!(icon_of(&[0, 1, 2, 3, 0, 9, 7], &lossy), None);
    }
}
