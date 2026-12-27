// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The places that list Arke's languages and can't be made from the list in `arke_lang`, each
//! checked against it. A new language that one of them lacks is reported by name, here and in
//! `cargo xtask i18n check`, instead of being found by a user.
//!
//! - **The READMEs.** A language with `readme: true` has `README.<code>.md` (`README.md` for
//!   English), and every README's language line links to every one of them, its own in bold. The
//!   README is a document someone writes, not a text the tool can make.
//! - **`.typos.toml`.** The rule that stops the spell checker from reading the locale files'
//!   lines lists every language but English (which it should check) and the Chinese ones (no
//!   words it reads). `cargo xtask i18n add` writes the line.
//! - **The changelogs.** Release notes are written in `arke_notes::LANGS` only: English and the
//!   two Chinese ones, a decision of its own that a new UI language doesn't change. They have to
//!   be languages of the list.
//! - **The installer.** Inno Setup has the languages of its own translation files
//!   (`installer/arke.iss`), each added only when this Inno Setup has the file. Each is named as
//!   a language of the list, as its code in lower case without the dash (`zhtw`, `ptbr`).
//! - **The Windows Explorer menu words, the access letters of each menu row** are texts, not
//!   places: they are in `locales/menus.yml` and checked with the menus' table by the app's
//!   `access_tests`.

use std::path::Path;

use anyhow::{Context as _, Result};
use arke_lang::LANGS;

/// Languages the `.typos.toml` rule leaves out, and why.
const NOT_IN_TYPOS: [&str; 3] = ["en", "zh-TW", "zh-CN"];

fn read(root: &Path, name: &str) -> Result<String> {
    std::fs::read_to_string(root.join(name)).with_context(|| name.to_owned())
}

/// What is wrong in the places that list the languages, none when they agree with the list.
pub(super) fn problems(root: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    readmes(root, &mut found);
    typos(root, &mut found)?;
    changelogs(&mut found);
    installer(root, &mut found)?;
    Ok(found)
}

/// The README of a language.
fn readme_name(code: &str) -> String {
    if code == arke_lang::FALLBACK {
        "README.md".to_owned()
    } else {
        format!("README.{code}.md")
    }
}

/// A language's link in the READMEs' language line, and its own, in bold.
fn link(code: &str, native: &str) -> String {
    format!("<a href=\"{}\">{native}</a>", readme_name(code))
}

fn bold(native: &str) -> String {
    format!("<b>{native}</b>")
}

fn readmes(root: &Path, found: &mut Vec<String>) {
    let with_readme: Vec<_> = LANGS.iter().filter(|lang| lang.readme).collect();
    for lang in LANGS {
        let name = readme_name(lang.code);
        let there = root.join(&name).is_file();
        let code = lang.code;
        if lang.readme && !there {
            found.push(format!(
                "{name}: {code} has `readme: true`, but the file isn't there"
            ));
        } else if !lang.readme && there {
            found.push(format!(
                "{name}: it is there, but {code} has `readme: false`"
            ));
        }
    }
    for lang in &with_readme {
        let name = readme_name(lang.code);
        let Ok(text) = read(root, &name) else {
            continue;
        };
        // The line of links to the READMEs: the others `<p align="center">` are the logo and
        // the badges.
        let is_line =
            |l: &&str| l.starts_with("<p align=\"center\">") && l.contains("href=\"README");
        let Some(line) = text.lines().find(is_line) else {
            found.push(format!("{name}: no line of links to the READMEs"));
            continue;
        };
        for other in &with_readme {
            let want = if other.code == lang.code {
                bold(other.native)
            } else {
                link(other.code, other.native)
            };
            if !line.contains(&want) {
                found.push(format!("{name}: the language line lacks {want}"));
            }
        }
        let shown = line.matches(" · ").count() + 1;
        if shown != with_readme.len() {
            found.push(format!(
                "{name}: the language line has {shown} languages, the list has {}",
                with_readme.len()
            ));
        }
    }
}

fn typos(root: &Path, found: &mut Vec<String>) -> Result<()> {
    let text = read(root, ".typos.toml")?;
    let start = "(?m)^  (";
    let Some(from) = text.find(start).map(|at| at + start.len()) else {
        found.push(".typos.toml: no rule that skips the locale files' language lines".to_owned());
        return Ok(());
    };
    let list = text[from..].split("): ").next().unwrap_or_default();
    let listed: Vec<&str> = list.split('|').collect();
    for lang in LANGS {
        let skipped = !NOT_IN_TYPOS.contains(&lang.code);
        if skipped != listed.contains(&lang.code) {
            found.push(format!(
                ".typos.toml: {} {} in the rule that skips the locale files' lines",
                lang.code,
                if skipped { "should be" } else { "shouldn't be" }
            ));
        }
    }
    for name in listed {
        if arke_lang::find(name).is_none() {
            found.push(format!(".typos.toml: {name} is not a language of the list"));
        }
    }
    Ok(())
}

fn changelogs(found: &mut Vec<String>) {
    for code in arke_notes::LANGS {
        if arke_lang::find(code).is_none() {
            found.push(format!(
                "arke_notes::LANGS: {code} is not a language of the list"
            ));
        }
    }
}

fn installer(root: &Path, found: &mut Vec<String>) -> Result<()> {
    let text = read(root, "installer/arke.iss")?;
    let mut in_languages = false;
    for line in text.lines() {
        if line.starts_with('[') {
            in_languages = line.trim() == "[Languages]";
        } else if in_languages && let Some(rest) = line.strip_prefix("Name: \"") {
            let name = rest.split('"').next().unwrap_or_default();
            let known = LANGS
                .iter()
                .any(|lang| lang.code.to_ascii_lowercase().replace('-', "") == name);
            if !known {
                found.push(format!(
                    "installer/arke.iss: language {name} is not one of the list"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    /// A tree with just the files this reads, in the shape the repository has them.
    fn tree(readme_line: &str, typos: &str, iss: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        for lang in LANGS.iter().filter(|lang| lang.readme) {
            let own = readme_line.replace(&link(lang.code, lang.native), &bold(lang.native));
            write(&readme_name(lang.code), &own);
        }
        write(".typos.toml", typos);
        std::fs::create_dir_all(dir.path().join("installer")).unwrap();
        write("installer/arke.iss", iss);
        dir
    }

    fn line() -> String {
        let links: Vec<String> = LANGS
            .iter()
            .filter(|lang| lang.readme)
            .map(|lang| link(lang.code, lang.native))
            .collect();
        format!("<p align=\"center\">{}</p>", links.join(" · "))
    }

    fn typos_rule() -> String {
        let listed: Vec<&str> = LANGS
            .iter()
            .map(|lang| lang.code)
            .filter(|code| !NOT_IN_TYPOS.contains(code))
            .collect();
        format!(
            "extend-ignore-re = [\"(?m)^  ({}): .*$\"]\n",
            listed.join("|")
        )
    }

    #[test]
    fn a_tree_that_follows_the_list_has_no_problems() {
        let iss = "[Languages]\nName: \"en\"; x\nName: \"zhtw\"; x\n[Messages]\n";
        let dir = tree(&line(), &typos_rule(), iss);
        assert_eq!(problems(dir.path()).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn names_the_place_that_lacks_a_language() {
        let typos = typos_rule().replace("|th", "");
        let dir = tree(&line(), &typos, "[Languages]\nName: \"klingon\"; x\n");
        let found = problems(dir.path()).unwrap();
        let has = |start: &str| found.iter().any(|p| p.contains(start));
        assert!(has(".typos.toml: th should be"), "{found:?}");
        assert!(has("language klingon"), "{found:?}");
        // A README whose language line lost its separators.
        let first = LANGS.iter().find(|lang| lang.readme).unwrap();
        let name = readme_name(first.code);
        std::fs::write(dir.path().join(&name), line().replace(" · ", "")).unwrap();
        let found = problems(dir.path()).unwrap();
        let has = |start: &str| found.iter().any(|p| p.contains(start));
        assert!(has(&format!("{name}: the language line")), "{found:?}");
        // A README for a language that says it has none.
        if let Some(none) = LANGS.iter().find(|lang| !lang.readme) {
            std::fs::write(dir.path().join(readme_name(none.code)), "x").unwrap();
            let found = problems(dir.path()).unwrap();
            assert!(
                found.iter().any(|p| p.contains("`readme: false`")),
                "{found:?}"
            );
        }
    }
}
