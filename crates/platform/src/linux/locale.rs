// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's language and regional formats, from the POSIX locale variables (`LC_ALL`, `LANG`,
//! ...), as the C library and gettext read them.

use crate::locale::display_locale_for;

/// UI language: `ARKE_LANG` wins, otherwise the language the desktop is shown in, or English when
/// Arke has no translation for it.
pub fn ui_locale() -> String {
    if let Ok(lang) = std::env::var("ARKE_LANG") {
        return lang;
    }
    system_display_locale().unwrap_or("en").to_owned()
}

/// The language the desktop shows its own texts in, as one of Arke's locales; `None` when Arke
/// has no translation for it, or the locale is plain C.
pub fn system_display_locale() -> Option<&'static str> {
    display_locale_for(&messages_locale(env)?)
}

/// The user's regional format as a locale name (`zh-TW`, `en-US`), empty when none is set.
pub fn user_locale_name() -> String {
    ["LC_ALL", "LC_TIME", "LANG"]
        .into_iter()
        .find_map(|var| env(var).filter(|value| !value.is_empty()))
        .and_then(|value| locale_name(&value))
        .unwrap_or_default()
}

fn env(var: &str) -> Option<String> {
    std::env::var(var).ok()
}

/// The language messages are shown in, as gettext picks it: the first of `LC_ALL`, `LC_MESSAGES`
/// and `LANG` that is set, unless `LANGUAGE` lists one first. `LANGUAGE` counts only when that
/// locale isn't plain C, as in gettext.
fn messages_locale(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|name| var(name).filter(|value| !value.is_empty()))?;
    let name = locale_name(&locale)?;
    let listed = var("LANGUAGE").and_then(|list| list.split(':').find_map(locale_name));
    Some(listed.unwrap_or(name))
}

/// A POSIX locale (`zh_TW.UTF-8`, `sr_RS@latin`) as a locale name (`zh-TW`, `sr-RS`); `None` for
/// the C locale, which names no language.
fn locale_name(posix: &str) -> Option<String> {
    let base = posix.split(['.', '@']).next().unwrap_or_default();
    (!base.is_empty() && base != "C" && base != "POSIX").then(|| base.replace('_', "-"))
}

#[cfg(test)]
mod tests {
    use super::{locale_name, messages_locale};

    fn vars<'a>(set: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |name| {
            set.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn posix_locales_become_locale_names() {
        assert_eq!(locale_name("zh_TW.UTF-8").as_deref(), Some("zh-TW"));
        assert_eq!(locale_name("de_AT@euro").as_deref(), Some("de-AT"));
        assert_eq!(locale_name("ja").as_deref(), Some("ja"));
        assert_eq!(locale_name("C.UTF-8"), None);
        assert_eq!(locale_name("POSIX"), None);
        assert_eq!(locale_name(""), None);
    }

    /// The order gettext reads the variables in.
    #[test]
    fn messages_follow_gettext() {
        let lang = [("LANG", "zh_TW.UTF-8")];
        assert_eq!(messages_locale(vars(&lang)).as_deref(), Some("zh-TW"));
        let over = [("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "ja_JP.UTF-8")];
        assert_eq!(messages_locale(vars(&over)).as_deref(), Some("ja-JP"));
        let all = [("LC_ALL", "fr_FR.UTF-8"), ("LC_MESSAGES", "ja_JP.UTF-8")];
        assert_eq!(messages_locale(vars(&all)).as_deref(), Some("fr-FR"));
        // An empty value counts as unset.
        let empty = [("LC_ALL", ""), ("LANG", "de_DE.UTF-8")];
        assert_eq!(messages_locale(vars(&empty)).as_deref(), Some("de-DE"));
        let listed = [("LANG", "en_US.UTF-8"), ("LANGUAGE", "zh_CN:en")];
        assert_eq!(messages_locale(vars(&listed)).as_deref(), Some("zh-CN"));
        // Under the C locale gettext doesn't look at LANGUAGE.
        let plain = [("LANG", "C.UTF-8"), ("LANGUAGE", "zh_CN")];
        assert_eq!(messages_locale(vars(&plain)), None);
        assert_eq!(messages_locale(vars(&[])), None);
    }
}
