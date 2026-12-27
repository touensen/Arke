// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What is wrong with a translation: the checks `merge` makes before it writes anything, and
//! `cargo xtask i18n check` (and the test over every language) makes over the locale files.
//!
//! A text is checked against the English one of its key:
//!
//! - it isn't empty (unless the English text is blank too: `confirm.gap`);
//! - it has the same `%{variables}`, no fewer and no more. The one exception is on purpose: a
//!   language without plural forms (`arke_lang::Plural::Single`) says `%{count}` in its `_one`
//!   text, where the English one writes "1 file";
//! - it has the same number of line breaks;
//! - an access key (`access.*`) is one character: a letter or digit, or `-` for none, and for a
//!   language that writes the key after the text, as `(C)`, a Latin one.
//!
//! That the key is a letter of the row's own words, and that no two rows of a menu share one, is
//! checked with the menus' table, which is in the app: `explorer::menu::access::access_tests`.

use arke_lang::{AccessKeys, Lang, Plural};

use super::placeholders;

/// What a language's entry in `arke_lang` says about how its texts are written. A copy of those
/// fields: a language `add` is just writing is not in the list yet.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rules {
    pub(super) plural: Plural,
    pub(super) keys: AccessKeys,
}

impl From<&Lang> for Rules {
    fn from(lang: &Lang) -> Self {
        Self {
            plural: lang.plural,
            keys: lang.keys,
        }
    }
}

/// What is wrong with `text`, the text of `key` in a language written by `rules`, whose English
/// text is `en`; nothing when it is fine.
pub(super) fn problems(key: &str, rules: Rules, en: &str, text: &str) -> Vec<String> {
    let mut found = Vec::new();
    if text.trim().is_empty() && !en.trim().is_empty() {
        found.push("is empty".to_owned());
    }
    let want = placeholders(en);
    let have = placeholders(text);
    // `%{count}` in the `_one` text of a language that has one form for every number.
    // (`_trash` is the Linux wording of a key: `confirm.no_bin_others_one_trash`.)
    let one_form =
        (key.ends_with("_one") || key.ends_with("_one_trash")) && rules.plural == Plural::Single;
    for name in want.difference(&have) {
        found.push(format!("lacks {name}"));
    }
    for name in have.difference(&want) {
        if !(one_form && *name == "%{count}") {
            found.push(format!("has {name}, which the English text doesn't"));
        }
    }
    let (breaks, want_breaks) = (text.matches('\n').count(), en.matches('\n').count());
    if breaks != want_breaks {
        found.push(format!(
            "has {breaks} line breaks, the English text has {want_breaks}"
        ));
    }
    if key.starts_with("access.") {
        found.extend(access_problem(rules, text));
    }
    found
}

/// What is wrong with `text` as an access key of a language written by `rules`.
fn access_problem(rules: Rules, text: &str) -> Option<String> {
    let mut chars = text.chars();
    let (Some(key), None) = (chars.next(), chars.next()) else {
        return Some(format!(
            "is {text:?}: an access key is one character, or - for none"
        ));
    };
    if key == '-' {
        return None;
    }
    if rules.keys == AccessKeys::AfterText && !key.is_ascii_alphanumeric() {
        return Some(format!(
            "is {key:?}: written after the text as ({key}), it has to be a Latin letter"
        ));
    }
    (!key.is_alphanumeric()).then(|| format!("is {key:?}, not a letter or digit (or - for none)"))
}

/// What a translator may want to look at in `text` but isn't wrong: a full stop that the English
/// text doesn't have.
pub(super) fn warnings(en: &str, text: &str) -> Vec<String> {
    let stop = |s: &str| s.trim_end().ends_with(['.', '。']);
    if stop(text) && !stop(en) {
        vec!["ends with a full stop, the English text doesn't".to_owned()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    fn lang(code: &str) -> Rules {
        Rules::from(arke_lang::find(code).unwrap())
    }

    #[test]
    fn a_text_has_the_variables_and_line_breaks_of_the_english_one() {
        let de = lang("de");
        assert!(problems("a.b", de, "Hi %{name}", "Hallo %{name}").is_empty());
        let lacks = problems("a.b", de, "Hi %{name}", "Hallo");
        assert_eq!(lacks, ["lacks %{name}"]);
        let stray = problems("a.b", de, "Hi", "Hallo %{who}");
        assert_eq!(stray, ["has %{who}, which the English text doesn't"]);
        let breaks = problems("a.b", de, "One\nTwo", "Eins Zwei");
        assert_eq!(breaks, ["has 0 line breaks, the English text has 1"]);
        // %USERPROFILE% has no braces and is not a variable.
        assert!(problems("a.b", de, "Type %USERPROFILE%", "Tippe %USERPROFILE%").is_empty());
    }

    #[test]
    fn a_text_is_not_empty_unless_the_english_one_is_blank() {
        let de = lang("de");
        assert_eq!(problems("a.b", de, "Open", " "), ["is empty"]);
        assert!(problems("confirm.gap", de, " ", "").is_empty());
    }

    /// A language with one form for every number says `%{count}` in the `_one` text, where the
    /// English one says "1 file"; one with two forms may not.
    #[test]
    fn count_in_a_one_text_is_for_the_languages_without_plural_forms() {
        let (ja, de) = (lang("ja"), lang("de"));
        assert!(problems("x.done_one", ja, "1 file", "%{count} 個").is_empty());
        let other = problems("x.done_other", ja, "%{count} files", "個");
        assert_eq!(other, ["lacks %{count}"]);
        let two_forms = problems("x.done_one", de, "1 Datei", "%{count} Datei");
        assert_eq!(two_forms.len(), 1);
    }

    #[test]
    fn an_access_key_is_one_letter_or_a_dash() {
        let (de, ja) = (lang("de"), lang("ja"));
        assert!(problems("access.copy", de, "C", "K").is_empty());
        assert!(problems("access.copy", de, "C", "-").is_empty());
        assert!(problems("access.copy", lang("ru"), "C", "К").is_empty());
        assert_eq!(problems("access.copy", de, "C", "Ko").len(), 1);
        assert_eq!(problems("access.copy", de, "C", "").len(), 2);
        assert_eq!(problems("access.copy", de, "C", "(").len(), 1);
        // After the text it is a Latin letter, as `(C)` is typed on any keyboard.
        assert!(problems("access.copy", ja, "C", "C").is_empty());
        assert_eq!(problems("access.copy", ja, "C", "コ").len(), 1);
    }

    #[test]
    fn a_full_stop_the_english_text_lacks_is_a_warning() {
        assert_eq!(warnings("Open", "Öffnen.").len(), 1);
        assert_eq!(warnings("Open", "開く。").len(), 1);
        assert!(warnings("Done.", "Fertig.").is_empty());
        assert!(warnings("Open", "Öffnen").is_empty());
        assert!(warnings("Done.", "Fertig").is_empty());
    }
}
