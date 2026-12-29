// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Texts built into the exe compressed (`build.rs`): the interface texts of `locales/*.yml`, the
//! changelogs and the license texts. Each is unpacked when something first asks for it.
//!
//! The interface texts are one block per language plus one for the keys, which the languages
//! share. Only the languages used are unpacked: the one shown, and English for a text it doesn't
//! have. `rust_i18n::i18n!` would keep every language uncompressed in the exe and load all of them
//! into memory at the first text.

use std::borrow::Cow;
use std::io::Read as _;
use std::sync::OnceLock;

/// Looked up for every text drawn, with keys of Arke's own: a fast hash will do.
type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;

/// `(language, its texts packed)`, in the order of [`TABLES`].
const LANGUAGES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/languages.rs"));
const KEYS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/keys.z"));

/// What stands for a text a language doesn't have.
const NONE: &str = "\u{1}";

/// The languages Arke has texts in (`en`, `zh-TW`...): those of `locales/*.yml`, which are the
/// languages of `arke_lang` (a test checks it).
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "only the Linux desktop entry lists every language"
    )
)]
pub(crate) fn locales() -> impl Iterator<Item = &'static str> {
    LANGUAGES.iter().map(|(name, _)| *name)
}

/// The text `packed` holds.
pub(crate) fn unpack(packed: &[u8]) -> String {
    let mut text = String::new();
    if let Err(err) = flate2::read::ZlibDecoder::new(packed).read_to_string(&mut text) {
        // Packed by this build and part of the exe: only a damaged exe gets here.
        log::error!("a text built into Arke can't be unpacked: {err}");
    }
    text
}

/// `packed`'s NUL-separated texts. They are used for as long as Arke runs.
fn table(packed: &[u8]) -> Vec<&'static str> {
    let text: &'static str = Box::leak(unpack(packed).into_boxed_str());
    text.split('\0').collect()
}

/// Each key's place in the languages' tables.
fn places() -> &'static HashMap<&'static str, usize> {
    static PLACES: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    PLACES.get_or_init(|| table(KEYS).into_iter().zip(0..).collect())
}

/// What a key ends in when its text is the Linux wording of the key without it. Linux desktops
/// call the Recycle Bin the Trash, so `recycle.title_trash` holds what `recycle.title` says
/// there (`locales/trash.yml`). The call sites ask for the plain key on both systems.
const LINUX_SUFFIX: &str = "_trash";

/// For each key that has a Linux wording, the place of the key that holds it.
fn linux_places() -> &'static HashMap<usize, usize> {
    static LINUX: OnceLock<HashMap<usize, usize>> = OnceLock::new();
    LINUX.get_or_init(|| {
        let places = places();
        places
            .iter()
            .filter_map(|(key, at)| Some((*places.get(key.strip_suffix(LINUX_SUFFIX)?)?, *at)))
            .collect()
    })
}

/// The text at `at` in `texts` as this system shows it: the Linux wording on Linux when the
/// language has one, otherwise the text itself. `None` for a text the language doesn't have.
fn shown(texts: &[&'static str], at: usize) -> Option<&'static str> {
    let has = |at: usize| texts.get(at).copied().filter(|text| *text != NONE);
    if cfg!(target_os = "linux")
        && let Some(text) = linux_places().get(&at).and_then(|at| has(*at))
    {
        return Some(text);
    }
    has(at)
}

/// The texts of `locale`; `None` for a language Arke doesn't have.
fn language(locale: &str) -> Option<&'static [&'static str]> {
    static TABLES: [OnceLock<Vec<&'static str>>; LANGUAGES.len()] =
        [const { OnceLock::new() }; LANGUAGES.len()];
    let at = LANGUAGES.iter().position(|(name, _)| *name == locale)?;
    Some(TABLES[at].get_or_init(|| table(LANGUAGES[at].1)))
}

/// The text of a key in the language shown: `t!("menu.open")`, or with what it leaves open filled
/// in, `t!("sel.count", count = 3)`. `locale = "de"` asks in that language instead.
///
/// In place of `rust_i18n::t!`, which writes the whole lookup out at each of the two thousand
/// places that ask for a text: here each is one call.
macro_rules! t {
    ($key:expr $(,)?) => {
        $crate::texts::text(&$key)
    };
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::texts::text_with(&$key, &[$((stringify!($name), &$value)),+])
    };
}

/// The text of `key` in the language shown, else in English, else the key (for `t!`).
pub(crate) fn text(key: &str) -> Cow<'static, str> {
    text_in(&rust_i18n::locale(), key)
}

/// [`text`] with each `%{name}` replaced (for `t!`).
pub(crate) fn text_with(key: &str, parts: &[(&str, &dyn std::fmt::Display)]) -> Cow<'static, str> {
    let names: Vec<&str> = parts.iter().map(|(name, _)| *name).collect();
    let values: Vec<String> = parts.iter().map(|(_, value)| value.to_string()).collect();
    let asked = names.iter().position(|name| *name == "locale");
    let text = asked.map_or_else(|| text(key), |at| text_in(&values[at], key));
    Cow::Owned(rust_i18n::replace_patterns(&text, &names, &values))
}

fn text_in(locale: &str, key: &str) -> Cow<'static, str> {
    let found = language(locale).and_then(|texts| shown(texts, *places().get(key)?));
    found
        .map(Cow::Borrowed)
        // Another language's text, or none.
        .or_else(|| crate::_rust_i18n_try_translate(locale, key))
        .unwrap_or_else(|| Cow::Owned(key.to_owned()))
}

/// The interface texts, for [`text`] and what else asks `rust_i18n`.
pub(crate) struct Packed;

impl rust_i18n::Backend for Packed {
    fn available_locales(&self) -> Vec<Cow<'_, str>> {
        LANGUAGES
            .iter()
            .map(|(name, _)| Cow::Borrowed(*name))
            .collect()
    }

    fn translate(&self, locale: &str, key: &str) -> Option<Cow<'_, str>> {
        let texts = language(locale)?;
        shown(texts, *places().get(key)?).map(Cow::Borrowed)
    }

    /// Every text but the Linux wordings, which show in place of the keys they belong to.
    fn messages_for_locale(&self, locale: &str) -> Option<Vec<(Cow<'_, str>, Cow<'_, str>)>> {
        let texts = language(locale)?;
        Some(
            places()
                .iter()
                .filter(|(key, _)| !key.ends_with(LINUX_SUFFIX))
                .filter_map(|(key, at)| Some((*key, shown(texts, *at)?)))
                .map(|(key, text)| (Cow::Borrowed(key), Cow::Borrowed(text)))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use rust_i18n::Backend as _;

    use super::*;

    /// Every text of `locales/*.yml` comes out as written there, in every language; on Linux a
    /// text that has a Linux wording comes out as that.
    #[test]
    fn every_text_comes_out_as_written() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/locales");
        let written = rust_i18n_support::load_locales(dir, |_| false);
        // The files have the languages of the list, no more and no fewer (`arke_lang::LANGS`).
        let mut files: Vec<&str> = written.keys().map(String::as_str).collect();
        files.sort_unstable();
        let mut listed: Vec<&str> = arke_lang::codes().collect();
        listed.sort_unstable();
        assert_eq!(
            files, listed,
            "the locale files and the language list differ"
        );
        assert_eq!(Packed.available_locales().len(), written.len());
        for (locale, texts) in written {
            assert!(texts.len() > 1000, "{locale} has {} texts", texts.len());
            let mut linux_wordings = 0;
            for (key, text) in &texts {
                let linux = texts.get(&format!("{key}{LINUX_SUFFIX}"));
                linux_wordings += usize::from(linux.is_some());
                let expected = if cfg!(target_os = "linux") {
                    linux.unwrap_or(text)
                } else {
                    text
                };
                assert_eq!(
                    Packed.translate(&locale, key).as_deref(),
                    Some(expected.as_str()),
                    "{locale} {key}"
                );
            }
            assert!(linux_wordings > 0, "{locale} has no Linux wordings");
            let all = Packed.messages_for_locale(&locale).unwrap();
            assert_eq!(all.len(), texts.len() - linux_wordings, "{locale}");
        }
        assert_eq!(Packed.translate("en", "no.such.key"), None);
        assert_eq!(Packed.translate("xx", "conflict.go"), None);
    }

    /// A Linux wording stands for a key that exists and keeps its `%{placeholders}`, or the text
    /// would lose a name or a count.
    #[test]
    fn a_linux_wording_keeps_the_placeholders_of_its_key() {
        fn placeholders(text: &str) -> Vec<&str> {
            let mut found: Vec<&str> = text
                .split("%{")
                .skip(1)
                .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
                .collect();
            found.sort_unstable();
            found
        }
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/locales");
        for (locale, texts) in rust_i18n_support::load_locales(dir, |_| false) {
            for (key, text) in &texts {
                let Some(base) = key.strip_suffix(LINUX_SUFFIX) else {
                    continue;
                };
                let base_text = texts
                    .get(base)
                    .unwrap_or_else(|| panic!("{locale} {key} has no {base}"));
                assert_eq!(
                    placeholders(text),
                    placeholders(base_text),
                    "{locale} {key}"
                );
            }
        }
    }
}
