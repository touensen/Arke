// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Translations from gettext catalogs (`.mo` files), for the names in `.desktop` files that
//! Ubuntu and Mint move out of them into language packs: the entry has `Name=Image Viewer` and
//! `X-Ubuntu-Gettext-Domain=eog`, and the Chinese is in
//! `/usr/share/locale-langpack/zh_TW/LC_MESSAGES/eog.mo`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;

/// Catalogs bigger than this are not read; real ones are well under a few megabytes.
const MAX_CATALOG_BYTES: u64 = 32 * 1024 * 1024;

/// The magic number of a `.mo` file, in the file's own byte order.
const MAGIC: u32 = 0x9504_12de;

/// The messages of one catalog: the English text and its translation.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    messages: HashMap<String, String>,
}

impl Catalog {
    /// The catalog in `data`, a GNU `.mo` file of either byte order; `None` when it is not one
    /// or is cut short. Entries with a context and entries that are not text are left out, a
    /// plural entry counts by its first form.
    pub fn parse(data: &[u8]) -> Option<Self> {
        let big = match read_u32(data, 0, false)? {
            MAGIC => false,
            m if m.swap_bytes() == MAGIC => true,
            _ => return None,
        };
        let word = |at: usize| read_u32(data, at, big).and_then(|v| usize::try_from(v).ok());
        // Revisions 0 and 1 share the layout this reads; the major number is the upper half.
        if word(4)? >> 16 > 1 {
            return None;
        }
        let count = word(8)?;
        let originals = word(12)?;
        let translations = word(16)?;
        // Each table is `count` pairs of (length, offset).
        let table_len = count.checked_mul(8)?;
        for table in [originals, translations] {
            if table.checked_add(table_len)? > data.len() {
                return None;
            }
        }
        let string = |table: usize, index: usize| -> Option<&[u8]> {
            let at = table.checked_add(index.checked_mul(8)?)?;
            let len = word(at)?;
            let start = word(at.checked_add(4)?)?;
            data.get(start..start.checked_add(len)?)
        };
        let mut messages = HashMap::new();
        for index in 0..count {
            let (Some(original), Some(translation)) =
                (string(originals, index), string(translations, index))
            else {
                continue;
            };
            // The header is the empty message; a context is cut off from its text by 0x04.
            if original.is_empty() || original.contains(&4) {
                continue;
            }
            // Plural messages are `singular NUL plural` and one text per form.
            let first = |bytes: &[u8]| bytes.split(|b| *b == 0).next().map(<[u8]>::to_vec);
            let (Some(original), Some(translation)) = (first(original), first(translation)) else {
                continue;
            };
            let (Ok(original), Ok(translation)) =
                (String::from_utf8(original), String::from_utf8(translation))
            else {
                continue;
            };
            if !translation.is_empty() {
                messages.insert(original, translation);
            }
        }
        Some(Self { messages })
    }

    /// The translation of `message`, if the catalog has one.
    pub fn get(&self, message: &str) -> Option<&str> {
        self.messages.get(message).map(String::as_str)
    }
}

/// The 32-bit number at `at`, `None` past the end.
fn read_u32(data: &[u8], at: usize, big: bool) -> Option<u32> {
    let bytes: [u8; 4] = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(if big {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    })
}

/// Whether `name` is one plain path part, so that it cannot lead out of the folders searched.
fn plain(name: &str) -> bool {
    !name.is_empty() && name != ".." && !name.contains(['/', '\0'])
}

/// The catalogs read so far, by domain and language; `None` for one no folder has.
type Catalogs = HashMap<(String, String), Option<Arc<Catalog>>>;

/// The catalog of `domain` for the language folder `lang` (`zh_TW`), from the first data folder
/// that has it: language packs before the plain locale folder. Each is read once.
fn catalog(domain: &str, lang: &str) -> Option<Arc<Catalog>> {
    static CATALOGS: OnceLock<Mutex<Catalogs>> = OnceLock::new();
    if !plain(domain) || !plain(lang) {
        return None;
    }
    let mut cache = CATALOGS.get_or_init(Mutex::default).lock();
    cache
        .entry((domain.to_owned(), lang.to_owned()))
        .or_insert_with(|| load(domain, lang).map(Arc::new))
        .clone()
}

/// Reads the catalog of `domain` for `lang` from the data folders.
fn load(domain: &str, lang: &str) -> Option<Catalog> {
    let file = format!("{lang}/LC_MESSAGES/{domain}.mo");
    let mut dirs: Vec<PathBuf> = Vec::new();
    for data in super::xdg::data_dirs() {
        dirs.push(data.join("locale-langpack"));
        dirs.push(data.join("locale"));
    }
    dirs.iter().find_map(|dir| read_file(&dir.join(&file)))
}

fn read_file(path: &Path) -> Option<Catalog> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CATALOG_BYTES {
        return None;
    }
    Catalog::parse(&std::fs::read(path).ok()?)
}

/// `message` in the language of `langs` (folder names, best first, as `locale_keys` gives
/// them), from the catalog of `domain`; `None` when no catalog has it translated.
pub fn translate(domain: &str, langs: &[String], message: &str) -> Option<String> {
    langs
        .iter()
        .find_map(|lang| catalog(domain, lang)?.get(message).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::{Catalog, MAGIC};

    /// A `.mo` file with `messages` (original, translation), in the given byte order.
    fn mo(messages: &[(&[u8], &[u8])], big: bool) -> Vec<u8> {
        let put = |out: &mut Vec<u8>, v: u32| {
            out.extend_from_slice(&if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            });
        };
        let n = u32::try_from(messages.len()).unwrap();
        let originals = 28;
        let translations = originals + n * 8;
        let mut offset = translations + n * 8;
        let mut out = Vec::new();
        for v in [MAGIC, 0, n, originals, translations, 0, 0] {
            put(&mut out, v);
        }
        let mut strings = Vec::new();
        for side in [0, 1] {
            for (a, b) in messages {
                let text = if side == 0 { a } else { b };
                put(&mut out, u32::try_from(text.len()).unwrap());
                put(&mut out, offset);
                strings.extend_from_slice(text);
                strings.push(0);
                offset += u32::try_from(text.len()).unwrap() + 1;
            }
        }
        out.extend_from_slice(&strings);
        out
    }

    const MESSAGES: &[(&[u8], &[u8])] = &[
        (b"", b"Content-Type: text/plain; charset=UTF-8\n"),
        (b"Image Viewer", "影像檢視器".as_bytes()),
        (b"Open", b""),
        (b"menu\x04Edit", "選單編輯".as_bytes()),
        (b"One file\0%d files", "一個檔案\0%d 個檔案".as_bytes()),
        (b"Bad", b"\xff\xfe"),
    ];

    #[test]
    fn both_byte_orders_are_read() {
        for big in [false, true] {
            let catalog = Catalog::parse(&mo(MESSAGES, big)).unwrap();
            assert_eq!(catalog.get("Image Viewer"), Some("影像檢視器"));
            // Untranslated, header, context, and broken text are not messages.
            assert_eq!(catalog.get("Open"), None);
            assert_eq!(catalog.get(""), None);
            assert_eq!(catalog.get("Edit"), None);
            assert_eq!(catalog.get("menu\x04Edit"), None);
            assert_eq!(catalog.get("Bad"), None);
            // A plural counts by its first form.
            assert_eq!(catalog.get("One file"), Some("一個檔案"));
        }
    }

    #[test]
    fn corrupt_files_are_refused_not_panicked_on() {
        let good = mo(MESSAGES, false);
        assert_eq!(Catalog::parse(&[]), None);
        assert_eq!(Catalog::parse(b"not a catalog at all"), None);
        // Every cut of a good file is either refused or reads fewer messages; none panics.
        for len in 0..good.len() {
            let _ = Catalog::parse(&good[..len]);
        }
        let mut huge = good.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Catalog::parse(&huge), None);
        let mut future = good.clone();
        future[4..8].copy_from_slice(&0x0002_0000_u32.to_le_bytes());
        assert_eq!(Catalog::parse(&future), None);
        // A string that points outside the file is skipped.
        let mut wild = good;
        wild[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        let catalog = Catalog::parse(&wild).unwrap();
        assert_eq!(catalog.get("Image Viewer"), None);
        assert_eq!(catalog.get("One file"), Some("一個檔案"));
    }
}
