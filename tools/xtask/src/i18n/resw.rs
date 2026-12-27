// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Another project's translations, read from `.resw` files in a folder on this disk.
//!
//! Files (files-community/Files, MIT) keeps its texts as `Strings/<language>/Resources.resw`.
//! Nothing is downloaded: `--files <dir>` names a folder where a checkout of those files already
//! is, `<dir>/en-US/Resources.resw` for their English and `<dir>/<language folder>/Resources.resw`
//! for the language being added. Only where Arke's English text is, word for word, their English
//! text is their translation taken: the same words in the same program, not a guess at what ours
//! should be. The rest becomes the glossary at the top of the file to translate.
//!
//! Their license is in `THIRD_PARTY_NOTICES.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};

/// Most terms a glossary lists.
const GLOSSARY_MAX: usize = 150;

/// Fewest of Arke's English texts a term has to be in to be worth a line of the glossary.
const GLOSSARY_MIN_TEXTS: usize = 3;

/// The texts of a `.resw` file, by name.
type Texts = BTreeMap<String, String>;

/// Their English and their texts in one language.
pub(super) struct Source {
    en: Texts,
    other: Texts,
}

/// The texts of `.resw` file `xml`, by name: the `<value>` of each `<data name="...">`.
pub(super) fn parse(xml: &str) -> Result<Texts> {
    let xml = xml.replace("\r\n", "\n");
    let mut texts = Texts::new();
    let mut rest = xml.as_str();
    while let Some(at) = rest.find("<data") {
        let after = &rest[at + "<data".len()..];
        // `<data` and then a space: not `<database>`.
        if !after.starts_with(char::is_whitespace) {
            rest = after;
            continue;
        }
        let tag_end = after
            .find('>')
            .ok_or_else(|| anyhow!("a <data> tag is never closed"))?;
        let (tag, body) = (&after[..tag_end], &after[tag_end + 1..]);
        if tag.trim_end().ends_with('/') {
            rest = body;
            continue;
        }
        let close = body
            .find("</data>")
            .ok_or_else(|| anyhow!("a <data> element is never closed"))?;
        let name = attribute(tag, "name");
        let value = element(&body[..close], "value");
        rest = &body[close + "</data>".len()..];
        if let (Some(name), Some(value)) = (name, value) {
            texts.insert(name, value);
        }
    }
    Ok(texts)
}

/// The value of attribute `name` in the text of a start tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(at) = tag[from..].find(name) {
        let start = from + at;
        let after = tag[start + name.len()..].trim_start();
        if tag[..start].ends_with(char::is_whitespace)
            && let Some(value) = after.strip_prefix('=')
        {
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let inner = &value[1..];
            return Some(unescape(&inner[..inner.find(quote)?]));
        }
        from = start + name.len();
    }
    None
}

/// The text of the first element `name` in `body`; `None` for an empty one (`<value />`).
fn element(body: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let inner = &body[body.find(&open)? + open.len()..];
    let inner = &inner[..inner.find(&format!("</{name}>"))?];
    let cdata = inner
        .strip_prefix("<![CDATA[")
        .and_then(|text| text.strip_suffix("]]>"));
    Some(cdata.map_or_else(|| unescape(inner), str::to_owned))
}

/// `text` with XML's character references (`&amp;`, `&#10;`, `&#x1F;`) read.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let read = after
            .find(';')
            .and_then(|end| reference(&after[..end]).map(|c| (c, end)));
        if let Some((c, end)) = read {
            out.push(c);
            rest = &after[end + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The character a reference (the part between `&` and `;`) stands for.
fn reference(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// The subfolders of `dir`, by name.
fn folders(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let entry = entry?;
        if entry.path().is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The folder of `dir` that holds the texts of language `code`: `named` when it is given, else
/// the one called as the code, else the only one that starts with its language (`vi` for
/// `vi-VN`).
fn language_folder(dir: &Path, code: &str, named: Option<&str>) -> Result<PathBuf> {
    if let Some(name) = named {
        let path = dir.join(name);
        if path.is_dir() {
            return Ok(path);
        }
        bail!("{} has no folder {name}", dir.display());
    }
    let all = folders(dir)?;
    if let Some(name) = all.iter().find(|name| name.eq_ignore_ascii_case(code)) {
        return Ok(dir.join(name));
    }
    let primary = code.split('-').next().unwrap_or(code).to_ascii_lowercase();
    let prefix = format!("{primary}-");
    let near: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower == primary || lower.starts_with(&prefix)
        })
        .collect();
    match near.as_slice() {
        [name] => Ok(dir.join(name)),
        [] => bail!(
            "{} has no folder for {code}: pass the folder's name with --files-folder (it has {})",
            dir.display(),
            all.join(", ")
        ),
        many => bail!(
            "{} has several folders for {code} ({}): pass the one with --files-folder",
            dir.display(),
            many.join(", ")
        ),
    }
}

/// The `.resw` file in `folder`: `Resources.resw`, or the only one there is.
fn resw_in(folder: &Path) -> Result<PathBuf> {
    let standard = folder.join("Resources.resw");
    if standard.is_file() {
        return Ok(standard);
    }
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).with_context(|| folder.display().to_string())? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("resw"))
        {
            found.push(path);
        }
    }
    let [only] = found.as_slice() else {
        bail!("{} has no Resources.resw", folder.display());
    };
    Ok(only.clone())
}

fn read(folder: &Path) -> Result<Texts> {
    let file = resw_in(folder)?;
    let xml = std::fs::read_to_string(&file).with_context(|| file.display().to_string())?;
    parse(&xml).with_context(|| file.display().to_string())
}

impl Source {
    /// The texts under `dir`: their English (`en-US`) and the language `code`, whose folder is
    /// `named` or found by its name.
    pub(super) fn load(dir: &Path, code: &str, named: Option<&str>) -> Result<Self> {
        let en = language_folder(dir, "en-US", None).context("their English texts")?;
        let other = language_folder(dir, code, named)?;
        Ok(Self {
            en: read(&en)?,
            other: read(&other)?,
        })
    }

    /// Their translations by their English text: each English text with every different
    /// translation it has (an English word can be two strings of theirs).
    fn by_english(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (name, english) in &self.en {
            let Some(text) = self.other.get(name).filter(|text| !text.trim().is_empty()) else {
                continue;
            };
            let known = by.entry(english.as_str()).or_default();
            if !known.contains(&text.as_str()) {
                known.push(text);
            }
        }
        by
    }

    /// Their translation of each of `ours` (key and English text) whose English text is theirs
    /// word for word and has one translation. Also how many were left out for having several.
    pub(super) fn matching<'a>(
        &self,
        ours: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> (BTreeMap<String, String>, usize) {
        let by = self.by_english();
        let mut found = BTreeMap::new();
        let mut several = 0;
        for (key, english) in ours {
            match by.get(english).map(Vec::as_slice) {
                Some([only]) => {
                    found.insert(key.to_owned(), (*only).to_owned());
                }
                Some([_, _, ..]) => several += 1,
                _ => {}
            }
        }
        (found, several)
    }

    /// Their terms that Arke's English texts use, with their translation: for the translator of
    /// the rest to say the same word for the same thing. A term is a short English text of theirs
    /// (a word or three) that is, as a whole word, in at least a few of `ours`; the most used
    /// come first.
    pub(super) fn glossary<'a>(
        &self,
        ours: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(String, String)> {
        let lowered: Vec<String> = ours.into_iter().map(str::to_lowercase).collect();
        let mut terms: Vec<(usize, String, String)> = Vec::new();
        let mut seen = BTreeSet::new();
        for (english, translations) in self.by_english() {
            let term = english.trim().trim_end_matches(['…', ':', '.']).trim();
            let usable = (3..=30).contains(&term.chars().count())
                && term.split_whitespace().count() <= 3
                && term.chars().any(char::is_alphabetic)
                && !term.contains(['%', '{', '\n']);
            if !usable || !seen.insert(term.to_lowercase()) {
                continue;
            }
            let needle = term.to_lowercase();
            let uses = lowered
                .iter()
                .filter(|text| has_word(text, &needle))
                .count();
            if uses >= GLOSSARY_MIN_TEXTS {
                let said: Vec<&str> = translations
                    .iter()
                    .map(|t| t.trim().trim_end_matches(['…', ':', '.']).trim())
                    .take(2)
                    .collect();
                terms.push((uses, term.to_owned(), said.join(" / ")));
            }
        }
        terms.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        terms.truncate(GLOSSARY_MAX);
        terms
            .into_iter()
            .map(|(_, term, said)| (term, said))
            .collect()
    }
}

/// Whether `needle` is in `hay` as a whole word or phrase: not inside a longer word.
fn has_word(hay: &str, needle: &str) -> bool {
    hay.match_indices(needle).any(|(at, _)| {
        let before = hay[..at].chars().next_back();
        let after = hay[at + needle.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// A `.resw` file of `texts`, as theirs are written (for tests).
#[cfg(test)]
pub(super) fn write_test_resw(folder: &Path, texts: &[(&str, &str)]) {
    use std::fmt::Write as _;
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root>\n");
    for (name, value) in texts {
        let _ = writeln!(xml, "<data name=\"{name}\"><value>{value}</value></data>");
    }
    xml.push_str("</root>\n");
    std::fs::create_dir_all(folder).unwrap_or_default();
    std::fs::write(folder.join("Resources.resw"), xml).unwrap_or_default();
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    #[test]
    fn reads_names_values_and_character_references() {
        let xml = "<?xml version=\"1.0\"?>\r\n<root>\r\n\
            <resheader name=\"version\"><value>2.0</value></resheader>\r\n\
            <data name=\"Open\" xml:space=\"preserve\">\r\n  <value>Open &amp; run</value>\r\n\
              <comment>c</comment>\r\n</data>\r\n\
            <data name='Two' ><value>a&#10;b &#x41; &quot;q&quot;</value></data>\r\n\
            <data name=\"Cdata\"><value><![CDATA[x < y]]></value></data>\r\n\
            <data name=\"Empty\"><value /></data>\r\n\
            <database name=\"No\"><value>no</value></database>\r\n\
            </root>";
        let texts = parse(xml).unwrap();
        assert_eq!(texts["Open"], "Open & run");
        assert_eq!(texts["Two"], "a\nb A \"q\"");
        assert_eq!(texts["Cdata"], "x < y");
        assert!(!texts.contains_key("Empty") && !texts.contains_key("No"));
        assert!(!texts.contains_key("version"));
        assert!(parse("<data name=\"x\"><value>a</value>").is_err());
    }

    fn folder(root: &Path, name: &str, texts: &[(&str, &str)]) {
        write_test_resw(&root.join(name), texts);
    }

    /// Only an English text that is theirs word for word takes their translation: not one that
    /// differs by a letter, one they translate two ways, or an empty one.
    #[test]
    fn takes_their_translation_only_where_the_english_text_is_the_same() {
        let dir = tempfile::tempdir().unwrap();
        folder(
            dir.path(),
            "en-US",
            &[
                ("A", "Open"),
                ("B", "Rename"),
                ("C", "Copy"),
                ("D", "Copy"),
                ("E", "Delete"),
            ],
        );
        folder(
            dir.path(),
            "xx-XX",
            &[
                ("A", "Mở"),
                ("B", "Đổi tên"),
                ("C", "Sao chép"),
                ("D", "Chép"),
                ("E", " "),
            ],
        );
        let source = Source::load(dir.path(), "xx", None).unwrap();
        let ours = [
            ("k.open", "Open"),
            ("k.open_with", "Open with"),
            ("k.rename", "Rename"),
            ("k.copy", "Copy"),
            ("k.delete", "Delete"),
            ("k.lower", "open"),
        ];
        let (found, several) = source.matching(ours);
        assert_eq!(found["k.open"], "Mở");
        assert_eq!(found["k.rename"], "Đổi tên");
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(several, 1, "Copy is two texts of theirs");
    }

    #[test]
    fn finds_the_folder_of_a_language_or_asks() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["en-US", "vi-VN", "zh-Hans", "zh-Hant", "pt-BR"] {
            folder(dir.path(), name, &[("A", "x")]);
        }
        let find = |code: &str, named: Option<&str>| language_folder(dir.path(), code, named);
        assert!(find("vi", None).unwrap().ends_with("vi-VN"));
        assert!(find("pt-BR", None).unwrap().ends_with("pt-BR"));
        assert!(find("PT-br", None).unwrap().ends_with("pt-BR"));
        assert!(find("zh-CN", Some("zh-Hans")).unwrap().ends_with("zh-Hans"));
        let two = find("zh-CN", None).unwrap_err().to_string();
        assert!(two.contains("zh-Hans, zh-Hant"), "{two}");
        let none = find("th", None).unwrap_err().to_string();
        assert!(none.contains("--files-folder"), "{none}");
        assert!(find("th", Some("th-TH")).is_err());
    }

    #[test]
    fn the_glossary_lists_their_terms_that_our_texts_use() {
        let dir = tempfile::tempdir().unwrap();
        folder(
            dir.path(),
            "en-US",
            &[
                ("A", "Folder"),
                ("B", "Open..."),
                ("C", "Zebra"),
                ("D", "Pin"),
                ("E", "Name"),
            ],
        );
        folder(
            dir.path(),
            "xx-XX",
            &[
                ("A", "Thư mục"),
                ("B", "Mở..."),
                ("C", "Ngựa vằn"),
                ("D", "Ghim"),
                ("E", "Tên"),
            ],
        );
        let source = Source::load(dir.path(), "xx", None).unwrap();
        let ours = [
            "New folder",
            "Folder options",
            "Open the folder",
            "Open",
            "Open in a tab",
            "Open with",
            "Pinned",
            "File name",
        ];
        let glossary = source.glossary(ours);
        // "Open" (four texts) and "Folder" (three): not "Zebra" (none), "Pin" (inside "Pinned" is
        // not a word) or "Name" (one).
        let open = ("Open".to_owned(), "Mở".to_owned());
        let folder = ("Folder".to_owned(), "Thư mục".to_owned());
        assert_eq!(glossary, [open, folder]);
    }
}
