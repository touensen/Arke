// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `cargo xtask i18n add <code> ...`: the first step of a new language.
//!
//! It writes the language's entry in `crates/lang/src/lib.rs` (and its line in `.typos.toml`),
//! fills what another project's translations (`--files <dir>`, see `resw.rs`) give word for word,
//! and writes the file of the texts that are left, with the rules and a glossary at its top, for
//! a translator. `merge` takes the translated file in.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use arke_lang::{AccessKeys, Plural};

use super::checks::{Rules, problems};
use super::resw::Source;
use super::{Origin, check_lang, english_texts, merge_with, missing_text, report_for};

/// The line of `crates/lang/src/lib.rs` the entries are written above.
const MARKER: &str = "    // xtask i18n add inserts a new language above this line.";

/// What opens the list of languages in `.typos.toml`'s rule that skips their lines.
const TYPOS_LIST: &str = "(?m)^  (";

const USAGE: &str = "usage: cargo xtask i18n add <code> --native <name> --system <names> \
    --keys <in-word|after-text> --plural <one-other|single> [--script <words>] \
    [--text-locale <tag>[:bare]] [--readme] [--files <dir> [--files-folder <name>]] \
    [--with <language>] [--out <file>]";

/// The fields of an entry of `arke_lang::LANGS`.
struct NewLang {
    code: String,
    native: String,
    system: Vec<String>,
    scripts: Vec<String>,
    keys: AccessKeys,
    plural: Plural,
    /// The tag, and whether a bare language counts as the same.
    text_locale: Option<(String, bool)>,
    readme: bool,
}

/// What `add` takes besides the entry.
#[derive(Default)]
struct Options {
    files: Option<PathBuf>,
    files_folder: Option<String>,
    with: Option<String>,
    out: Option<PathBuf>,
}

fn names(list: &str) -> Vec<String> {
    list.split(',')
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

fn parse_args(args: &[String]) -> Result<(NewLang, Options)> {
    let code = args.first().ok_or_else(|| anyhow!(USAGE))?.clone();
    let mut new = NewLang {
        code,
        native: String::new(),
        system: Vec::new(),
        scripts: Vec::new(),
        keys: AccessKeys::InWord,
        plural: Plural::OneOther,
        text_locale: None,
        readme: false,
    };
    let (mut keys, mut plural) = (None, None);
    let mut options = Options::default();
    let mut rest = args[1..].iter();
    while let Some(flag) = rest.next() {
        if flag == "--readme" {
            new.readme = true;
            continue;
        }
        let value = rest
            .next()
            .ok_or_else(|| anyhow!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--native" => new.native.clone_from(value),
            "--system" => new.system = names(value),
            "--script" => new.scripts = names(value),
            "--keys" => keys = Some(value.as_str()),
            "--plural" => plural = Some(value.as_str()),
            "--text-locale" => {
                let (tag, bare) = value
                    .strip_suffix(":bare")
                    .map_or((value.as_str(), false), |tag| (tag, true));
                new.text_locale = Some((tag.to_owned(), bare));
            }
            "--files" => options.files = Some(PathBuf::from(value)),
            "--files-folder" => options.files_folder = Some(value.clone()),
            "--with" => options.with = Some(value.clone()),
            "--out" => options.out = Some(PathBuf::from(value)),
            _ => bail!("unknown option {flag}\n{USAGE}"),
        }
    }
    new.keys = match keys {
        Some("in-word") => AccessKeys::InWord,
        Some("after-text") => AccessKeys::AfterText,
        _ => bail!("--keys is in-word (a letter of the words) or after-text, as (C)"),
    };
    new.plural = match plural {
        Some("one-other") => Plural::OneOther,
        Some("single") => Plural::Single,
        _ => bail!("--plural is one-other (a text for one, one for the rest) or single"),
    };
    Ok((new, options))
}

/// That the entry can be written: a new code, a name and system locales nothing else has.
fn validate(new: &NewLang) -> Result<()> {
    check_lang(&new.code)?;
    ensure!(
        arke_lang::find(&new.code).is_none(),
        "{} is a language already (crates/lang/src/lib.rs)",
        new.code
    );
    ensure!(
        !new.native.trim().is_empty() && !new.native.contains('\n'),
        "--native is what the language is called in its own words"
    );
    if let Some(same) = arke_lang::LANGS.iter().find(|l| l.native == new.native) {
        bail!("{} is the name of {} already", new.native, same.code);
    }
    ensure!(
        !new.system.is_empty(),
        "--system names the system locales that stand for it (`vi`, or `zh-hk,zh-mo`)"
    );
    for name in new.system.iter().chain(&new.scripts) {
        ensure!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "`{name}` is a system locale in lower case, such as `vi` or `zh-hk`"
        );
    }
    for name in &new.system {
        if let Some(other) = arke_lang::for_system(name) {
            bail!(
                "the system locale `{name}` stands for {} already",
                other.code
            );
        }
    }
    if let Some((tag, _)) = &new.text_locale {
        ensure!(!tag.is_empty(), "--text-locale is a tag such as ja-JP");
    }
    Ok(())
}

/// A list of names as Rust source: `&["a", "b"]`.
fn list(names: &[String]) -> String {
    if names.is_empty() {
        return "&[]".to_owned();
    }
    let quoted: Vec<String> = names.iter().map(|name| format!("{name:?}")).collect();
    format!("&[{}]", quoted.join(", "))
}

/// The entry as `crates/lang/src/lib.rs` writes it.
fn entry(new: &NewLang) -> String {
    let keys = match new.keys {
        AccessKeys::InWord => "AccessKeys::InWord",
        AccessKeys::AfterText => "AccessKeys::AfterText",
    };
    let plural = match new.plural {
        Plural::OneOther => "Plural::OneOther",
        Plural::Single => "Plural::Single",
    };
    let text_locale = match &new.text_locale {
        None => "None".to_owned(),
        Some((tag, bare)) => format!(
            "Some(TextLocale {{\n            tag: {tag:?},\n            bare_counts: {bare},\n        }})"
        ),
    };
    format!(
        "    Lang {{\n        code: {:?},\n        native: {:?},\n        system: {},\n        \
         system_scripts: {},\n        keys: {keys},\n        plural: {plural},\n        \
         text_locale: {text_locale},\n        readme: {},\n    }},\n",
        new.code,
        new.native,
        list(&new.system),
        list(&new.scripts),
        new.readme
    )
}

/// `lib` with the entry of `new` above the marker line.
fn insert_entry(lib: &str, new: &NewLang) -> Result<String> {
    ensure!(
        lib.matches(MARKER).count() == 1,
        "crates/lang/src/lib.rs should have the line `{}` once, where the entries are added",
        MARKER.trim()
    );
    let eol = if lib.contains("\r\n") { "\r\n" } else { "\n" };
    let entry = entry(new).replace('\n', eol);
    Ok(lib.replacen(MARKER, &format!("{entry}{MARKER}"), 1))
}

/// `.typos.toml` with `code` in the rule that skips the lines of the locale files' languages.
fn patch_typos(typos: &str, code: &str) -> Result<String> {
    let start = typos
        .find(TYPOS_LIST)
        .ok_or_else(|| anyhow!(".typos.toml has no rule that skips the locale files' lines"))?
        + TYPOS_LIST.len();
    let end = start
        + typos[start..]
            .find("): ")
            .ok_or_else(|| anyhow!(".typos.toml's rule for the locale files is not a list"))?;
    if typos[start..end].split('|').any(|listed| listed == code) {
        return Ok(typos.to_owned());
    }
    Ok(format!("{}|{code}{}", &typos[..end], &typos[end..]))
}

/// What the file to translate starts with: the rules, and the glossary.
fn preface(new: &NewLang, glossary: &[(String, String)]) -> String {
    let access = match new.keys {
        AccessKeys::InWord => {
            "the letter of its row's own word that picks it, underlined in the menu; \
             two rows of a menu can't share one; - when none is left (the app's access_tests \
             check it)"
        }
        AccessKeys::AfterText => {
            "a Latin letter, written after the text as (C): the English row's own is fine; \
             - for none"
        }
    };
    let plural = match new.plural {
        Plural::OneOther => {
            "`..._one` is the text for exactly one, `..._other` for every other number (0 too)"
        }
        Plural::Single => {
            "one form for every number: the same text under `..._one` and `..._other`, with \
             %{count} in both"
        }
    };
    let mut out = format!(
        "# Translating Arke into {} ({}).\n#\n# The rules\n\
         # - One line per text: key<TAB>text. What comes after the text is ignored; the English \
         text is there to read.\n\
         # - Keep the key as it is. Keep every %{{name}}, and add none. %USERPROFILE% (no braces) \
         stays too.\n\
         # - ⏎ is a line break: as many as the English text has, in the same places.\n\
         # - No full stop where the English text has none: most texts are labels. Keep … and the \
         shortcuts (Ctrl+F) as they are.\n\
         # - No text is left empty.\n\
         # - access.*: one character, {access}.\n\
         # - Counted texts: {plural}.\n\
         # - Arke, file extensions and the names of programs are not translated.\n\
         # `cargo xtask i18n merge {} <this file>` checks all of it and writes nothing if a text \
         fails.\n",
        new.native, new.code, new.code
    );
    if !glossary.is_empty() {
        out.push_str(
            "#\n# Terms of Arke's English texts and the same term in the translation of Files \
             (files-community/Files, MIT). Use the same word where it fits.\n",
        );
        for (term, said) in glossary {
            let _ = writeln!(out, "#   {term}  =>  {said}");
        }
    }
    out.push_str("#\n");
    out
}

/// Runs `cargo xtask i18n add`: what it did, for the person who ran it.
pub(super) fn run(root: &Path, args: &[String]) -> Result<String> {
    let (new, options) = parse_args(args)?;
    validate(&new)?;
    let lib_path = root.join("crates/lang/src/lib.rs");
    let typos_path = root.join(".typos.toml");
    let read =
        |path: &Path| std::fs::read_to_string(path).with_context(|| path.display().to_string());
    // Everything that can fail before the first file is written.
    let lib = insert_entry(&read(&lib_path)?, &new)?;
    let typos = patch_typos(&read(&typos_path)?, &new.code)?;
    let source = options
        .files
        .as_deref()
        .map(|dir| Source::load(dir, &new.code, options.files_folder.as_deref()))
        .transpose()?;
    let ours = english_texts(root)?;
    let english = |key: &str| {
        ours.iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, en)| en.as_str())
    };

    std::fs::write(&lib_path, lib).with_context(|| lib_path.display().to_string())?;
    std::fs::write(&typos_path, typos).with_context(|| typos_path.display().to_string())?;
    let mut said = format!(
        "{} is in crates/lang/src/lib.rs and .typos.toml\n",
        new.code
    );

    let rules = Rules {
        plural: new.plural,
        keys: new.keys,
    };
    let mut glossary = Vec::new();
    if let Some(source) = &source {
        let pairs = ours.iter().map(|(key, en)| (key.as_str(), en.as_str()));
        let (found, several) = source.matching(pairs);
        // Their text has to pass what a translator's does.
        let mut taken = BTreeMap::new();
        let mut failed = 0;
        for (key, text) in found {
            if problems(&key, rules, english(&key), &text).is_empty() {
                taken.insert(key, text);
            } else {
                failed += 1;
            }
        }
        let merged = merge_with(root, &new.code, rules, &taken, Origin::Files)?;
        let _ = writeln!(
            said,
            "{} texts taken from Files; left out: {several} they translate in several ways, \
             {failed} that fail the checks",
            merged.written
        );
        glossary = source.glossary(ours.iter().map(|(_, en)| en.as_str()));
    }

    let text = missing_text(
        root,
        &new.code,
        options.with.as_deref(),
        &preface(&new, &glossary),
    )?;
    let out = options
        .out
        .unwrap_or_else(|| root.join(format!("target/i18n-{}.tsv", new.code)));
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    std::fs::write(&out, &text).with_context(|| out.display().to_string())?;
    let left = text.lines().filter(|l| !l.starts_with('#')).count();
    let _ = writeln!(
        said,
        "{left} texts to translate -> {}\nthen: cargo xtask i18n merge {} {}",
        out.display(),
        new.code,
        out.display()
    );
    said.push_str(&report_for(root, &new.code)?);
    Ok(said)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::super::resw::write_test_resw;
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn reads_the_options_and_asks_for_the_ones_the_compiler_would() {
        let (new, options) = parse_args(&args(&[
            "xx",
            "--native",
            "Xxish",
            "--system",
            "xx,xy",
            "--keys",
            "after-text",
            "--plural",
            "single",
            "--text-locale",
            "xx-XX:bare",
            "--readme",
            "--files",
            "d",
            "--out",
            "o",
        ]))
        .unwrap();
        assert_eq!((new.code.as_str(), new.native.as_str()), ("xx", "Xxish"));
        assert_eq!(new.system, ["xx", "xy"]);
        assert_eq!(new.keys, AccessKeys::AfterText);
        assert_eq!(new.plural, Plural::Single);
        assert_eq!(new.text_locale, Some(("xx-XX".to_owned(), true)));
        assert!(new.readme);
        assert_eq!(options.files, Some(PathBuf::from("d")));
        assert_eq!(options.out, Some(PathBuf::from("o")));
        // No access key style or plural forms: nothing is guessed.
        let no_keys = parse_args(&args(&["xx", "--native", "X", "--plural", "single"]));
        assert!(no_keys.is_err());
        let no_plural = parse_args(&args(&["xx", "--native", "X", "--keys", "in-word"]));
        assert!(no_plural.is_err());
        assert!(parse_args(&args(&["xx", "--bogus", "1"])).is_err());
    }

    #[test]
    fn refuses_a_language_that_is_there_or_whose_names_are_taken() {
        let base = [
            "--native", "Xxish", "--keys", "in-word", "--plural", "single",
        ];
        let with = |code: &str, system: &str, native: &str| {
            let mut list = vec![code, "--system", system];
            list.extend(base);
            list[4] = native;
            let (new, _) = parse_args(&args(&list)).unwrap();
            validate(&new)
        };
        assert!(with("xx", "xx", "Xxish").is_ok());
        assert!(with("ja", "xx", "Xxish").is_err(), "a language of the list");
        assert!(with("en", "xx", "Xxish").is_err());
        assert!(with("xx", "de", "Xxish").is_err(), "German's locale");
        assert!(with("xx", "xx", "Deutsch").is_err(), "German's name");
        assert!(with("xx", "XX", "Xxish").is_err(), "upper case");
        assert!(with("xx", "", "Xxish").is_err());
    }

    #[test]
    fn writes_an_entry_the_list_can_read() {
        let (new, _) = parse_args(&args(&[
            "xx",
            "--native",
            "Xxish",
            "--system",
            "xx",
            "--keys",
            "after-text",
            "--plural",
            "single",
            "--text-locale",
            "xx-XX",
        ]))
        .unwrap();
        let lib = format!("pub const LANGS: &[Lang] = &[\n{MARKER}\n];\n");
        let after = insert_entry(&lib, &new).unwrap();
        let want = "    Lang {
        code: \"xx\",
        native: \"Xxish\",
        system: &[\"xx\"],
        system_scripts: &[],
        keys: AccessKeys::AfterText,
        plural: Plural::Single,
        text_locale: Some(TextLocale {
            tag: \"xx-XX\",
            bare_counts: false,
        }),
        readme: false,
    },
";
        let expected = format!("pub const LANGS: &[Lang] = &[\n{want}{MARKER}\n];\n");
        assert_eq!(after, expected);
        assert!(insert_entry("no marker", &new).is_err());
    }

    #[test]
    fn puts_the_language_in_the_typos_rule_once() {
        let toml = "[default]\nextend-ignore-re = [\"(?m)^  (ja|de|th): .*$\"]\n";
        let once = patch_typos(toml, "vi").unwrap();
        assert!(once.contains("(ja|de|th|vi): .*$"), "{once}");
        assert_eq!(patch_typos(&once, "vi").unwrap(), once);
        assert!(patch_typos("nothing", "vi").is_err());
    }

    /// The whole of it on made-up files: the entry, the line in `.typos.toml`, what is taken from
    /// their translations, and the file left for the translator.
    #[test]
    fn adds_a_language_fills_what_it_can_and_leaves_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("crates/lang/src")).unwrap();
        std::fs::create_dir_all(root.join("crates/x/locales")).unwrap();
        std::fs::write(
            root.join("crates/lang/src/lib.rs"),
            format!("pub const LANGS: &[Lang] = &[\n{MARKER}\n];\n"),
        )
        .unwrap();
        std::fs::write(
            root.join(".typos.toml"),
            "extend-ignore-re = [\"(?m)^  (ja|de): .*$\"]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("crates/x/locales/x.yml"),
            "_version: 2\na.one:\n  en: One\n  zh-TW: 一\na.two:\n  en: \"Hi %{name}\"\n  zh-TW: 你好\n\
             a.three:\n  en: Three\n  zh-TW: 三\n",
        )
        .unwrap();
        let files = root.join("theirs");
        write_test_resw(
            &files.join("en-US"),
            &[("A", "One"), ("B", "Hi {0}"), ("C", "Three")],
        );
        // Theirs for "Three" drops nothing, but one of ours has a variable theirs lacks.
        write_test_resw(
            &files.join("xx-XX"),
            &[("A", "Eins"), ("B", "Hallo {0}"), ("C", "Drei")],
        );
        let out = root.join("todo.tsv");
        let said = run(
            root,
            &args(&[
                "xx",
                "--native",
                "Xxish",
                "--system",
                "xx",
                "--keys",
                "in-word",
                "--plural",
                "one-other",
                "--files",
                files.to_str().unwrap(),
                "--out",
                out.to_str().unwrap(),
                "--with",
                "zh-TW",
            ]),
        )
        .unwrap();
        let lib = std::fs::read_to_string(root.join("crates/lang/src/lib.rs")).unwrap();
        assert!(lib.contains("code: \"xx\"") && lib.contains(MARKER));
        let typos = std::fs::read_to_string(root.join(".typos.toml")).unwrap();
        assert!(typos.contains("(ja|de|xx): .*$"));
        let yml = std::fs::read_to_string(root.join("crates/x/locales/x.yml")).unwrap();
        assert!(yml.contains("  zh-TW: 一\n  xx: Eins\n"), "{yml}");
        assert!(yml.contains("  zh-TW: 三\n  xx: Drei\n"), "{yml}");
        assert!(
            !yml.contains("Hallo"),
            "their {{0}} is not our %{{name}}: {yml}"
        );
        let todo = std::fs::read_to_string(&out).unwrap();
        let rows: Vec<&str> = todo.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(rows, ["a.two\tHi %{name}\t你好"], "{todo}");
        assert!(
            todo.starts_with("# Translating Arke into Xxish (xx)."),
            "{todo}"
        );
        assert!(said.contains("2 texts taken from Files"), "{said}");
        assert!(said.contains("1 texts to translate"), "{said}");
        let sources =
            std::fs::read_to_string(root.join("tools/xtask/i18n/from_files.tsv")).unwrap();
        assert_eq!(sources, "xx\ta.one\nxx\ta.three\n");
    }
}
