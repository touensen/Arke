// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Translation helper: `cargo xtask i18n <status|report|check|missing|merge|add>`.
//!
//! The UI text lives in `crates/*/locales/*.yml` (rust-i18n, `_version: 2`): under each key, one
//! line per language. Adding a language by hand means editing the same files key by key, so this
//! works on flat files instead:
//!
//! ```text
//! cargo xtask i18n status                      keys per language, per locale file
//! cargo xtask i18n report                      per language: texts from Files, translated, missing
//! cargo xtask i18n check                       the checks below over every language, and the
//!                                              places that list the languages
//! cargo xtask i18n missing <lang> [--out F] [--with zh-TW]
//!                                              the keys that lack <lang>, one per line:
//!                                              key TAB English [TAB --with text]
//! cargo xtask i18n merge <lang> <file>         insert the translations (key TAB text) under
//!                                              each key, after its last language line
//! cargo xtask i18n add <code> --native <name> --system <names> --keys <in-word|after-text>
//!                      --plural <one-other|single> [--files <dir>] ...
//!                                              a new language: its entry in crates/lang, the
//!                                              texts taken from another project's translations
//!                                              (`resw.rs`), and the file of the rest to translate
//!                                              (`add.rs`)
//! ```
//!
//! Newlines inside a text are written as `⏎` in the flat files. Merging keeps the files'
//! comments and key order, leaves other keys alone, replaces a language line that already
//! exists, and writes nothing unless every text passes the checks (`checks.rs`): the same
//! `%{variables}` as the English text, no empty text, the same line breaks, access keys that are
//! one character. `check` makes them over every text there is; a test of this file does too, so a
//! text that comes in some other way can't get past it either.
//!
//! Which texts another project's translations gave is in `tools/xtask/i18n/from_files.tsv`
//! (`lang<TAB>key`); every other text of a language is its translator's. `report` counts them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};

use checks::{Rules, problems, warnings};

mod add;
mod checks;
mod places;
mod resw;

/// The texts that came from another project's translations, as `lang<TAB>key` lines.
const SOURCES: &str = "tools/xtask/i18n/from_files.tsv";

/// Stands for a newline in the flat files.
const NEWLINE: char = '⏎';

/// Who wrote the texts `merge_with` takes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// A person: what a translated file holds.
    Translator,
    /// Another project's translation of the same English text (`resw.rs`).
    Files,
}

/// What `merge_with` did.
struct Merged {
    /// How many texts it wrote.
    written: usize,
    /// What isn't wrong but is worth a look.
    warnings: Vec<String>,
}

/// One key of a locale file.
#[derive(Debug)]
struct Entry {
    key: String,
    /// `(language, decoded text)` in file order.
    langs: Vec<(String, String)>,
    /// Index into the file's lines of each of `langs`' lines (comments or blank lines may sit
    /// between them).
    at: Vec<usize>,
    /// Index into the file's lines of the first line after this key's language lines.
    end: usize,
}

impl Entry {
    fn text(&self, lang: &str) -> Option<&str> {
        self.langs
            .iter()
            .find(|(l, _)| l == lang)
            .map(|(_, t)| t.as_str())
    }
}

/// Parses a locale file's lines into its keys. Anything that isn't a comment, blank line,
/// `_version`, key or `  lang: value` line is an error, so the editor can't silently skip text.
fn parse(lines: &[&str]) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with('#')
            || line.starts_with("_version")
            || line.trim().is_empty()
        {
            continue;
        }
        if let Some(rest) = line.strip_prefix("  ") {
            let entry = entries
                .last_mut()
                .ok_or_else(|| anyhow!("line {}: text before any key", i + 1))?;
            let (lang, value) = rest
                .split_once(':')
                .ok_or_else(|| anyhow!("line {}: expected `lang: text`", i + 1))?;
            ensure!(
                !lang.is_empty() && !lang.contains(' '),
                "line {}: bad language",
                i + 1
            );
            entry.langs.push((
                lang.to_owned(),
                decode(value.trim_start()).with_context(|| format!("line {}", i + 1))?,
            ));
            entry.at.push(i);
            entry.end = i + 1;
        } else if let Some(key) = line.strip_suffix(':') {
            entries.push(Entry {
                key: key.to_owned(),
                langs: Vec::new(),
                at: Vec::new(),
                end: i + 1,
            });
        } else {
            bail!("line {}: unexpected `{line}`", i + 1);
        }
    }
    Ok(entries)
}

/// The text of a YAML scalar: plain, `"double"` (with `\\ \" \n \t \uXXXX`) or `'single'`.
fn decode(value: &str) -> Result<String> {
    if let Some(inner) = value.strip_prefix('\'') {
        let inner = inner
            .strip_suffix('\'')
            .ok_or_else(|| anyhow!("unterminated quote"))?;
        return Ok(inner.replace("''", "'"));
    }
    let Some(inner) = value.strip_prefix('"') else {
        return Ok(value.to_owned());
    };
    let inner = inner
        .strip_suffix('"')
        .ok_or_else(|| anyhow!("unterminated quote"))?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(c @ ('\\' | '"' | '/')) => out.push(c),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                let c = u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| anyhow!("bad \\u escape"))?;
                out.push(c);
            }
            other => bail!("unsupported escape \\{}", other.unwrap_or(' ')),
        }
    }
    Ok(out)
}

/// Text a YAML parser may read as a number or date: `0x1F`, `0o17`, `1_000`, `1e3`, `10:30`,
/// `2026-11-12`. Anything starting with a digit made only of such characters.
fn number_like(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit())
        && text.chars().all(|c| {
            c.is_ascii_hexdigit()
                || matches!(
                    c,
                    'x' | 'X' | 'o' | 'O' | 't' | 'T' | '_' | '.' | '+' | '-' | ':'
                )
        })
}

/// A YAML scalar for `text`: plain when that reads back as the same string, double-quoted
/// otherwise.
fn encode(text: &str) -> String {
    const WORDS: [&str; 10] = [
        "y", "n", "yes", "no", "on", "off", "true", "false", "null", "~",
    ];
    let first = text.chars().next();
    let plain = first.is_some_and(char::is_alphanumeric)
        && !text.ends_with(' ')
        && !text.ends_with(':')
        && !text.contains(": ")
        && !text.contains(" #")
        && !text.contains(['"', '\'', '\\', '\n', '\t'])
        && !WORDS.contains(&text.to_ascii_lowercase().as_str())
        && text.parse::<f64>().is_err()
        && !number_like(text);
    if plain {
        return text.to_owned();
    }
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The `%{name}` placeholders of a text.
fn placeholders(text: &str) -> BTreeSet<&str> {
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(start) = rest.find("%{") {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        found.insert(&rest[start..=start + len]);
        rest = &rest[start + len + 1..];
    }
    found
}

/// The locale files under `crates/*/locales/`, sorted.
fn locale_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for krate in std::fs::read_dir(root.join("crates")).context("crates/")? {
        let dir = krate?.path().join("locales");
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in read {
            let path = file?.path();
            if path.extension().is_some_and(|e| e == "yml") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn read_lines(path: &Path) -> Result<(String, String)> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    Ok((text, eol.to_owned()))
}

fn flat(text: &str) -> String {
    text.replace('\n', &NEWLINE.to_string())
}

fn unflat(text: &str) -> String {
    text.replace(NEWLINE, "\n")
}

/// That `lang` can be a language of the locale files: a code, and not the English they start from.
fn check_lang(lang: &str) -> Result<()> {
    ensure!(
        !lang.is_empty()
            && lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && lang != arke_lang::FALLBACK,
        "`{lang}` is not a language to add (use a code like vi or pt-BR)"
    );
    Ok(())
}

/// How the texts of `lang`, a language of `crates/lang`, are written.
fn listed(lang: &str) -> Result<Rules> {
    check_lang(lang)?;
    arke_lang::find(lang).map(Rules::from).ok_or_else(|| {
        anyhow!(
            "`{lang}` is not in crates/lang/src/lib.rs yet: `cargo xtask i18n add {lang} ...` \
             adds it"
        )
    })
}

/// Every key of the locale files, with its texts.
fn all_entries(root: &Path) -> Result<Vec<Entry>> {
    let mut all = Vec::new();
    for path in locale_files(root)? {
        let (text, _) = read_lines(&path)?;
        all.extend(parse(&text.lines().collect::<Vec<_>>())?);
    }
    Ok(all)
}

/// Every key and its English text.
fn english_texts(root: &Path) -> Result<Vec<(String, String)>> {
    let mut texts = Vec::new();
    for entry in all_entries(root)? {
        let en = entry
            .text(arke_lang::FALLBACK)
            .ok_or_else(|| anyhow!("{} has no English text", entry.key))?
            .to_owned();
        texts.push((entry.key, en));
    }
    Ok(texts)
}

/// `(lang, key)` of each text that came from another project's translations.
fn read_sources(root: &Path) -> Result<BTreeSet<(String, String)>> {
    let path = root.join(SOURCES);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(BTreeSet::new());
    };
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (lang, key) = line
                .split_once('\t')
                .ok_or_else(|| anyhow!("{}: expected `lang<TAB>key`: {line}", path.display()))?;
            Ok((lang.to_owned(), key.to_owned()))
        })
        .collect()
}

/// Records where the `keys` of `lang` came from: from another project's translations
/// ([`Origin::Files`]), or from a translator, which takes them off the list.
fn record_sources<'a>(
    root: &Path,
    lang: &str,
    keys: impl IntoIterator<Item = &'a str>,
    origin: Origin,
) -> Result<()> {
    let mut sources = read_sources(root)?;
    let mut changed = false;
    for key in keys {
        let entry = (lang.to_owned(), key.to_owned());
        changed |= match origin {
            Origin::Files => sources.insert(entry),
            Origin::Translator => sources.remove(&entry),
        };
    }
    if !changed {
        return Ok(());
    }
    let path = root.join(SOURCES);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    let mut text = String::new();
    for (lang, key) in &sources {
        let _ = writeln!(text, "{lang}\t{key}");
    }
    std::fs::write(&path, text).with_context(|| path.display().to_string())
}

/// How many texts a language has, and whose they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Count {
    /// From another project's translations, and not changed since.
    from_files: usize,
    /// A translator's.
    translated: usize,
    /// None yet.
    missing: usize,
}

/// The count for `lang`, among `entries`.
fn count(entries: &[Entry], sources: &BTreeSet<(String, String)>, lang: &str) -> Count {
    let mut count = Count::default();
    for entry in entries
        .iter()
        .filter(|e| e.text(arke_lang::FALLBACK).is_some())
    {
        if entry.text(lang).is_none() {
            count.missing += 1;
        } else if sources.contains(&(lang.to_owned(), entry.key.clone())) {
            count.from_files += 1;
        } else {
            count.translated += 1;
        }
    }
    count
}

/// The table of what `rows` count.
fn format_counts(rows: &[(String, Count)]) -> String {
    let mut out = String::from("language  from Files  translated  missing\n");
    for (lang, count) in rows {
        let _ = writeln!(
            out,
            "{lang:<8}  {:>10}  {:>10}  {:>7}",
            count.from_files, count.translated, count.missing
        );
    }
    out
}

/// What `report` prints: every language but English.
fn report(root: &Path) -> Result<String> {
    let entries = all_entries(root)?;
    let sources = read_sources(root)?;
    let rows: Vec<(String, Count)> = arke_lang::codes()
        .filter(|code| *code != arke_lang::FALLBACK)
        .map(|code| (code.to_owned(), count(&entries, &sources, code)))
        .collect();
    Ok(format_counts(&rows))
}

/// The same for one language.
fn report_for(root: &Path, lang: &str) -> Result<String> {
    let entries = all_entries(root)?;
    let counts = count(&entries, &read_sources(root)?, lang);
    Ok(format_counts(&[(lang.to_owned(), counts)]))
}

/// Everything wrong in the locale files and the places that list the languages, by name.
fn check_all(root: &Path) -> Result<Vec<String>> {
    let mut found = check_texts(root)?;
    found.extend(places::problems(root)?);
    Ok(found)
}

/// What is wrong with the texts: each against the English one, which languages have none, and
/// which texts are said to be from Files and aren't there.
fn check_texts(root: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let entries = all_entries(root)?;
    let mut has_text = BTreeSet::new();
    for entry in &entries {
        let Some(en) = entry.text(arke_lang::FALLBACK) else {
            found.push(format!("{} has no English text", entry.key));
            continue;
        };
        for (lang, text) in entry.langs.iter().filter(|(l, _)| l != arke_lang::FALLBACK) {
            let Some(known) = arke_lang::find(lang) else {
                found.push(format!(
                    "{}: has a text in {lang}, which is not in crates/lang/src/lib.rs",
                    entry.key
                ));
                continue;
            };
            has_text.insert((lang.as_str(), entry.key.as_str()));
            let key = &entry.key;
            for problem in problems(key, Rules::from(known), en, text) {
                found.push(format!(
                    "{lang} {key}: {problem}\n  en: {en}\n  {lang}: {text}"
                ));
            }
        }
    }
    for code in arke_lang::codes().filter(|code| *code != arke_lang::FALLBACK) {
        if !has_text.iter().any(|(lang, _)| *lang == code) {
            found.push(format!(
                "{code} is in crates/lang/src/lib.rs, but has no text yet"
            ));
        }
    }
    for (lang, key) in read_sources(root)? {
        if !has_text.contains(&(lang.as_str(), key.as_str())) {
            found.push(format!(
                "{SOURCES}: {lang} {key} has no text to be from Files"
            ));
        }
    }
    Ok(found)
}

/// Per locale file, how many keys each language has.
fn status(root: &Path) -> Result<()> {
    for path in locale_files(root)? {
        let (text, _) = read_lines(&path)?;
        let entries = parse(&text.lines().collect::<Vec<_>>())?;
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for (lang, _) in entries.iter().flat_map(|e| &e.langs) {
            *counts.entry(lang).or_default() += 1;
        }
        let name = path.file_name().map_or_default(|n| n.to_string_lossy());
        let langs: Vec<String> = counts.iter().map(|(l, n)| format!("{l} {n}")).collect();
        println!("{name}: {} keys; {}", entries.len(), langs.join(", "));
    }
    Ok(())
}

/// The flat file of keys without `lang`: `key TAB English [TAB context]`.
fn missing(root: &Path, lang: &str, context: Option<&str>) -> Result<String> {
    missing_text(root, lang, context, "")
}

/// [`missing`], with `preface` (comment lines) before the first line.
fn missing_text(root: &Path, lang: &str, context: Option<&str>, preface: &str) -> Result<String> {
    check_lang(lang)?;
    let mut out = String::from(preface);
    let _ = writeln!(
        out,
        "# key<TAB>English{}. Translate into {lang}; `{NEWLINE}` is a newline.",
        context.map_or_default(|c| format!("<TAB>{c}"))
    );
    for path in locale_files(root)? {
        let (text, _) = read_lines(&path)?;
        for entry in parse(&text.lines().collect::<Vec<_>>())? {
            if entry.text(lang).is_some() {
                continue;
            }
            let en = entry
                .text("en")
                .ok_or_else(|| anyhow!("{} has no English text", entry.key))?;
            let _ = write!(out, "{}\t{}", entry.key, flat(en));
            if let Some(c) = context {
                let _ = write!(out, "\t{}", flat(entry.text(c).unwrap_or_default()));
            }
            out.push('\n');
        }
    }
    Ok(out)
}

/// Inserts `translations` (key to text) as `lang` lines in the locale files. Returns how many
/// were written.
#[cfg(test)]
fn merge(root: &Path, lang: &str, translations: &BTreeMap<String, String>) -> Result<usize> {
    let merged = merge_with(root, lang, listed(lang)?, translations, Origin::Translator)?;
    Ok(merged.written)
}

/// Inserts `translations` (key to text) as `lang` lines in the locale files, for a language
/// written by `rules` (`add` has them before the language is in the list) and texts of `origin`.
/// Every text is checked first (`checks.rs`): if one fails,
/// nothing is written, and the error says what is wrong with each.
fn merge_with(
    root: &Path,
    lang: &str,
    rules: Rules,
    translations: &BTreeMap<String, String>,
    origin: Origin,
) -> Result<Merged> {
    check_lang(lang)?;
    let mut left: BTreeSet<&str> = translations.keys().map(String::as_str).collect();
    let mut written: Vec<&str> = Vec::new();
    let mut bad = Vec::new();
    let mut warned = Vec::new();
    let mut files = Vec::new();
    for path in locale_files(root)? {
        let (text, eol) = read_lines(&path)?;
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let entries = parse(&text.lines().collect::<Vec<_>>())?;
        // Back to front, so earlier line numbers stay valid while lines are inserted.
        let mut changed = false;
        for entry in entries.iter().rev() {
            let Some((key, new)) = translations.get_key_value(&entry.key) else {
                continue;
            };
            left.remove(key.as_str());
            let en = entry.text("en").unwrap_or_default();
            let wrong = problems(key, rules, en, new);
            if !wrong.is_empty() {
                let wrong = wrong.join("; ");
                bad.push(format!("{key}: {wrong}\n  en: {en}\n  {lang}: {new}"));
                continue;
            }
            for warning in warnings(en, new) {
                warned.push(format!("{key}: {warning}\n  en: {en}\n  {lang}: {new}"));
            }
            let line = format!("  {lang}: {}", encode(new));
            // Replace this language's line when it is there, else add after the last one.
            let existing = entry.langs.iter().position(|(l, _)| l == lang);
            if let Some(at) = existing.and_then(|n| entry.at.get(n)) {
                lines[*at] = line;
            } else {
                lines.insert(entry.end, line);
            }
            written.push(key.as_str());
            changed = true;
        }
        if changed {
            files.push((path, lines, eol));
        }
    }
    ensure!(
        bad.is_empty(),
        "{} texts fail the checks; nothing was written:\n{}",
        bad.len(),
        bad.join("\n")
    );
    ensure!(
        left.is_empty(),
        "keys not found in any locale file: {}",
        left.into_iter().collect::<Vec<_>>().join(", ")
    );
    for (path, lines, eol) in files {
        let mut out = lines.join(&eol);
        out.push_str(&eol);
        std::fs::write(&path, out).with_context(|| path.display().to_string())?;
    }
    record_sources(root, lang, written.iter().copied(), origin)?;
    warned.reverse();
    Ok(Merged {
        written: written.len(),
        warnings: warned,
    })
}

/// Reads `key TAB text` lines. Blank lines and `#` comments are skipped; extra columns after the
/// text are ignored, so a file from `missing` can be filled in place.
fn read_translations(text: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let (Some(key), Some(value)) = (cols.next(), cols.next()) else {
            bail!("line {}: expected `key<TAB>text`", i + 1);
        };
        ensure!(
            map.insert(key.to_owned(), unflat(value)).is_none(),
            "line {}: {key} appears twice",
            i + 1
        );
    }
    Ok(map)
}

/// `cargo xtask i18n ...`
pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: cargo xtask i18n status | report | check | missing <lang> [--out <file>] [--with <lang>] | merge <lang> <file> | add <code> ... (see tools/xtask/src/i18n/add.rs)";
    match args.first().map(String::as_str) {
        Some("status") => status(root),
        Some("report") => {
            print!("{}", report(root)?);
            Ok(())
        }
        Some("check") => {
            let found = check_all(root)?;
            for problem in &found {
                println!("{problem}");
            }
            // What this can't see: whether a menu row's letter is in its words, and whether two
            // rows of a menu share one. That is the menus' table, in the app.
            println!(
                "also run the app's tests of the access keys: cargo nextest run -p arke-app \
                 access_tests"
            );
            ensure!(found.is_empty(), "{} problems", found.len());
            Ok(())
        }
        Some("add") => {
            print!("{}", add::run(root, &args[1..])?);
            Ok(())
        }
        Some("missing") => {
            let lang = args.get(1).ok_or_else(|| anyhow!(USAGE))?;
            let mut out = None;
            let mut context = None;
            let mut rest = args[2..].iter();
            while let Some(flag) = rest.next() {
                let value = rest.next().ok_or_else(|| anyhow!(USAGE))?;
                match flag.as_str() {
                    "--out" => out = Some(value),
                    "--with" => context = Some(value.as_str()),
                    _ => bail!(USAGE),
                }
            }
            let text = missing(root, lang, context)?;
            match out {
                Some(file) => {
                    std::fs::write(file, &text).with_context(|| file.clone())?;
                    println!("{} keys to translate -> {file}", text.lines().count() - 1);
                }
                None => print!("{text}"),
            }
            Ok(())
        }
        Some("merge") => {
            let (Some(lang), Some(file)) = (args.get(1), args.get(2)) else {
                bail!(USAGE);
            };
            let text = std::fs::read_to_string(file).with_context(|| file.clone())?;
            let translations = read_translations(&text)?;
            let merged = merge_with(root, lang, listed(lang)?, &translations, Origin::Translator)?;
            println!("{} {lang} lines written", merged.written);
            for warning in &merged.warnings {
                println!("worth a look, {warning}");
            }
            print!("{}", report_for(root, lang)?);
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    const FILE: &str = "_version: 2

# a comment
a.one:
  en: One
  zh-TW: 一

# another
a.two:
  en: \"Hi %{name}\\n\"
  zh-TW: '你好 %{name}'
  zh-CN: 你好 %{name}
";

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("arke-xtask-i18n-{name}"));
        let dir = root.join("crates/x/locales");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.yml"), FILE).unwrap();
        root
    }

    #[test]
    fn reads_plain_and_quoted_scalars() {
        assert_eq!(decode("plain: x").unwrap(), "plain: x");
        assert_eq!(decode(r#""a\"b\\c\n""#).unwrap(), "a\"b\\c\n");
        assert_eq!(decode("'it''s'").unwrap(), "it's");
        assert!(decode("\"open").is_err());
    }

    #[test]
    fn writes_scalars_that_read_back_the_same() {
        for text in [
            "Open",
            "Nein",
            "No",
            "10",
            "a: b",
            "%{n} files",
            "C:\\x",
            "say \"hi\"",
            "a\nb",
            "ok #1",
            "Dossier :",
            "0x1F",
            "1_000",
            "0o17",
            "1e3",
            "10:30",
            "2026-11-12",
            ".inf",
            ".NaN",
            "+1",
            "True",
            "Off",
            "NULL",
            "~",
            "Y",
        ] {
            assert_eq!(decode(&encode(text)).unwrap(), text, "{text}");
        }
        assert_eq!(encode("Open"), "Open");
        assert_eq!(encode("No"), "\"No\"");
        for text in [
            "0x1F", "1_000", "0o17", ".inf", "true", "yes", "off", "null", "~",
        ] {
            assert!(encode(text).starts_with('"'), "{text} is quoted");
        }
        assert_eq!(encode("3 files"), "3 files");
        assert_eq!(encode("%{n} files"), "\"%{n} files\"");
    }

    #[test]
    fn finds_placeholders() {
        let found = placeholders("%{a} of %{b}, %USERPROFILE%, %{a}");
        assert_eq!(found, BTreeSet::from(["%{a}", "%{b}"]));
    }

    #[test]
    fn lists_missing_keys_and_merges_them_in_place() {
        let root = temp_root("merge");
        let flat_file = missing(&root, "ja", Some("zh-TW")).unwrap();
        assert!(flat_file.contains("a.one\tOne\t一\n"));
        assert!(flat_file.contains("a.two\tHi %{name}⏎\t你好 %{name}\n"));
        let translations = read_translations("a.one\t一つ\na.two\t%{name} さん⏎\n").unwrap();
        assert_eq!(merge(&root, "ja", &translations).unwrap(), 2);
        let after = std::fs::read_to_string(root.join("crates/x/locales/x.yml")).unwrap();
        assert!(after.contains("  zh-TW: 一\n  ja: 一つ\n\n# another"));
        assert!(after.contains("  zh-CN: 你好 %{name}\n  ja: \"%{name} さん\\n\"\n"));
        assert_eq!(missing(&root, "ja", None).unwrap().lines().count(), 1);
        // A second merge replaces the line instead of adding another.
        let again = read_translations("a.one\t壱\n").unwrap();
        merge(&root, "ja", &again).unwrap();
        let after = std::fs::read_to_string(root.join("crates/x/locales/x.yml")).unwrap();
        assert!(after.contains("  ja: 壱\n") && !after.contains("一つ"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A comment between a key's language lines doesn't make a replacement hit the wrong line.
    #[test]
    fn replaces_the_right_line_when_a_comment_sits_between_languages() {
        let root = std::env::temp_dir().join("arke-xtask-i18n-gap");
        let dir = root.join("crates/x/locales");
        std::fs::create_dir_all(&dir).unwrap();
        let file = "_version: 2
a.one:
  en: One
  # note
  zh-TW: 一

  ja: 古い
  zh-CN: 一
";
        std::fs::write(dir.join("x.yml"), file).unwrap();
        let translations = read_translations(
            "a.one	新しい
",
        )
        .unwrap();
        merge(&root, "ja", &translations).unwrap();
        let after = std::fs::read_to_string(dir.join("x.yml")).unwrap();
        assert_eq!(
            after,
            "_version: 2
a.one:
  en: One
  # note
  zh-TW: 一

  ja: 新しい
  zh-CN: 一
"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_changed_placeholders_and_unknown_keys() {
        let root = temp_root("refuse");
        let bad = read_translations("a.two\tHallo\n").unwrap();
        assert!(merge(&root, "de", &bad).is_err());
        let unknown = read_translations("nope\tx\n").unwrap();
        assert!(merge(&root, "de", &unknown).is_err());
        assert!(missing(&root, "en", None).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// One text that fails the checks keeps the whole file from being merged, and the error says
    /// what is wrong with each.
    #[test]
    fn writes_nothing_when_one_text_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("crates/x/locales/x.yml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, FILE).unwrap();
        let all = read_translations("a.one\t\na.two\tHallo\n").unwrap();
        let err = merge(dir.path(), "de", &all).unwrap_err().to_string();
        assert!(err.contains("a.one: is empty"), "{err}");
        assert!(err.contains("a.two: lacks %{name}"), "{err}");
        assert!(err.contains("has 0 line breaks"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FILE);
        let good = read_translations("a.one\tEins\na.two\tHallo %{name}⏎\n").unwrap();
        assert_eq!(merge(dir.path(), "de", &good).unwrap(), 2);
    }

    /// A text taken from another project's translations is counted as that until a translator
    /// writes it again.
    #[test]
    fn counts_the_texts_by_who_wrote_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("crates/x/locales/x.yml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, FILE).unwrap();
        let rules = listed("ja").unwrap();
        let theirs = read_translations("a.one\t一つ\n").unwrap();
        let merged = merge_with(dir.path(), "ja", rules, &theirs, Origin::Files).unwrap();
        assert_eq!(merged.written, 1);
        let count_of = |lang: &str| {
            let entries = all_entries(dir.path()).unwrap();
            count(&entries, &read_sources(dir.path()).unwrap(), lang)
        };
        let want = Count {
            from_files: 1,
            translated: 0,
            missing: 1,
        };
        assert_eq!(count_of("ja"), want);
        let sources = std::fs::read_to_string(dir.path().join(SOURCES)).unwrap();
        assert_eq!(sources, "ja\ta.one\n");
        // zh-TW has both; nothing of it is from Files.
        let tw = Count {
            from_files: 0,
            translated: 2,
            missing: 0,
        };
        assert_eq!(count_of("zh-TW"), tw);
        let written = read_translations("a.one\t壱\n").unwrap();
        merge(dir.path(), "ja", &written).unwrap();
        let now = Count {
            from_files: 0,
            translated: 1,
            missing: 1,
        };
        assert_eq!(count_of("ja"), now);
        let table = format_counts(&[("ja".to_owned(), now)]);
        let row: Vec<&str> = table.lines().nth(1).unwrap().split_whitespace().collect();
        assert_eq!(row, ["ja", "0", "1", "1"]);
    }

    /// What `merge` refuses is also found in a file written some other way.
    #[test]
    fn check_finds_what_merge_would_refuse_and_what_is_listed_but_missing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("crates/x/locales/x.yml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let yml = "_version: 2
a.one:
  en: One
  ja: \"\"
  xx: Eins
a.two:
  en: \"Hi %{name}\"
  ja: Hallo
";
        std::fs::write(&file, yml).unwrap();
        let found = check_texts(dir.path()).unwrap().join("\n");
        assert!(found.contains("ja a.one: is empty"), "{found}");
        assert!(found.contains("ja a.two: lacks %{name}"), "{found}");
        assert!(found.contains("a.one: has a text in xx"), "{found}");
        // A language of the list that has no text at all.
        let none = "de is in crates/lang/src/lib.rs, but has no text yet";
        assert!(found.contains(none), "{found}");
    }

    /// The real files: every text of every language passes the checks, every language of the
    /// list has texts, and the places that list the languages agree with the list. A language
    /// added with a text the checks refuse, or without a line in one of those places, fails here
    /// with its name.
    #[test]
    fn every_language_passes_the_checks() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        let found = check_all(root).unwrap();
        assert!(
            found.is_empty(),
            "{} problems:\n{}",
            found.len(),
            found.join("\n")
        );
        // The report has a row for every language of the list but English, under its header.
        let table = report(root).unwrap();
        assert_eq!(table.lines().count(), arke_lang::LANGS.len());
    }

    /// The changelogs have their own three languages: a UI language doesn't need release notes
    /// in it. Each of them is a language of the list.
    #[test]
    fn the_changelogs_languages_are_languages_of_the_list() {
        assert_eq!(arke_notes::LANGS, ["en", "zh-TW", "zh-CN"]);
        for code in arke_notes::LANGS {
            assert!(arke_lang::find(code).is_some(), "{code}");
        }
    }
}
