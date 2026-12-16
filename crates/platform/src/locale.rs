//! Which of Arke's languages a system locale stands for: the same rules on every system, fed the
//! locale names each system reports.

/// The locale of Arke's for a system locale name (`zh-HK`, `de-AT`, `pt_PT`): Traditional
/// Chinese ones (TW, HK, MO, Hant) map to zh-TW, other Chinese ones (CN, SG, Hans, plain zh) to
/// zh-CN, Japanese, German, Spanish and Portuguese ones to ja, de, es and pt-BR, Russian, French,
/// Korean and Thai ones to ru, fr, ko and th, everything else to English.
pub(crate) fn locale_for(system: &str) -> &'static str {
    let lower = system.to_ascii_lowercase();
    // Traditional first: "zh-Hant-CN" style names would otherwise look Simplified.
    if lower.starts_with("zh-tw")
        || lower.starts_with("zh-hk")
        || lower.starts_with("zh-mo")
        || lower.contains("hant")
    {
        "zh-TW"
    } else if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
        // zh-CN, zh-SG, zh-Hans-*, and plain zh default to Simplified.
        "zh-CN"
    } else if is_language(&lower, "ja") {
        "ja"
    } else if is_language(&lower, "de") {
        "de"
    } else if is_language(&lower, "es") {
        "es"
    } else if is_language(&lower, "pt") {
        // Portugal's Portuguese reads Brazilian text far better than English.
        "pt-BR"
    } else if is_language(&lower, "ru") {
        "ru"
    } else if is_language(&lower, "fr") {
        // fr-CA, fr-BE, fr-CH and the other regions read the same French.
        "fr"
    } else if is_language(&lower, "ko") {
        "ko"
    } else if is_language(&lower, "th") {
        "th"
    } else {
        "en"
    }
}

/// Whether the lower-case locale name is `code` itself or one of its regions (`de`, `de-AT`).
pub(crate) fn is_language(lower: &str, code: &str) -> bool {
    lower
        .strip_prefix(code)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_']))
}

/// [`locale_for`], but `None` for a language Arke has no locale for (it would read as English).
pub(crate) fn display_locale_for(name: &str) -> Option<&'static str> {
    let locale = locale_for(name);
    (locale != "en" || is_language(&name.to_ascii_lowercase(), "en")).then_some(locale)
}

/// Locale text is laid out in for UI language `ui` on a system whose user locale is `system`
/// (as the system's `user_locale_name` reports it), or `None` to keep the system's.
///
/// DirectWrite picks the font for characters the UI font lacks by this locale, and Han characters
/// shared by Chinese, Japanese and Korean take its shapes (U+7F29 in 「压缩」 is drawn
/// Traditional under `zh-TW`). A CJK UI language sets its own locale unless the system's is
/// already of that language and script, which keeps its region (`zh-HK` for a Traditional UI on
/// a Hong Kong system). Other UI languages keep the system's: the file names on it are most
/// likely written in its language.
pub fn text_locale(ui: &str, system: &str) -> Option<&'static str> {
    let lower = system.to_ascii_lowercase();
    let (own, same) = match ui {
        "zh-TW" => ("zh-TW", locale_for(system) == "zh-TW"),
        // A bare `zh` names no script, so it doesn't count as Simplified here.
        "zh-CN" => ("zh-CN", locale_for(system) == "zh-CN" && lower != "zh"),
        "ja" => ("ja-JP", is_language(&lower, "ja")),
        "ko" => ("ko-KR", is_language(&lower, "ko")),
        _ => return None,
    };
    (!same).then_some(own)
}

#[cfg(test)]
mod tests {
    use super::{display_locale_for, locale_for, text_locale};

    #[test]
    fn display_language_without_a_translation_is_none() {
        assert_eq!(display_locale_for("en-US"), Some("en"));
        assert_eq!(display_locale_for("zh-TW"), Some("zh-TW"));
        assert_eq!(display_locale_for("fr-FR"), Some("fr"));
        assert_eq!(display_locale_for("it-IT"), None);
    }

    /// A CJK UI language lays text out in its own locale, unless the system's is already of that
    /// language and script; other UI languages keep the system's.
    #[test]
    fn maps_ui_languages_to_text_locales() {
        for system in ["en-US", "zh-CN", "ja-JP", "ko-KR", "de-DE", ""] {
            assert_eq!(text_locale("zh-TW", system), Some("zh-TW"), "{system}");
        }
        for system in ["en-US", "zh-TW", "zh-HK", "ja-JP", "ko-KR", "zh", ""] {
            assert_eq!(text_locale("zh-CN", system), Some("zh-CN"), "{system}");
        }
        for system in ["en-US", "zh-TW", "zh-CN", "ko-KR", "jav"] {
            assert_eq!(text_locale("ja", system), Some("ja-JP"), "{system}");
        }
        for system in ["en-US", "zh-TW", "zh-CN", "ja-JP", "kok-IN"] {
            assert_eq!(text_locale("ko", system), Some("ko-KR"), "{system}");
        }
        // The system's own region stays (Hong Kong, Macao, Singapore glyph conventions).
        for (ui, system) in [
            ("zh-TW", "zh-TW"),
            ("zh-TW", "zh-HK"),
            ("zh-TW", "zh-MO"),
            ("zh-TW", "zh-Hant-TW"),
            ("zh-CN", "zh-CN"),
            ("zh-CN", "zh-SG"),
            ("zh-CN", "zh-Hans-HK"),
            ("ja", "ja-JP"),
            ("ja", "JA"),
            ("ko", "ko-KR"),
        ] {
            assert_eq!(text_locale(ui, system), None, "{ui} on {system}");
        }
        for ui in ["en", "de", "es", "pt-BR", "ru", "fr", "th", ""] {
            for system in ["en-US", "zh-TW", "zh-CN", "ja-JP", "ko-KR"] {
                assert_eq!(text_locale(ui, system), None, "{ui} on {system}");
            }
        }
    }

    #[test]
    fn maps_system_locales_to_ui_languages() {
        for tw in [
            "zh-TW",
            "zh-HK",
            "zh-MO",
            "zh-Hant",
            "zh-Hant-TW",
            "zh-Hant-CN",
        ] {
            assert_eq!(locale_for(tw), "zh-TW", "{tw}");
        }
        for cn in [
            "zh-CN",
            "zh-SG",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-Hans-HK",
            "zh",
            "ZH-cn",
        ] {
            assert_eq!(locale_for(cn), "zh-CN", "{cn}");
        }
        for (system, ui) in [
            ("ja-JP", "ja"),
            ("de-DE", "de"),
            ("de-AT", "de"),
            ("es-ES", "es"),
            ("es-MX", "es"),
            ("pt-BR", "pt-BR"),
            ("pt-PT", "pt-BR"),
            ("DE", "de"),
            ("ru-RU", "ru"),
            ("ru", "ru"),
            ("ru-UA", "ru"),
            ("fr-FR", "fr"),
            ("fr-CA", "fr"),
            ("fr-BE", "fr"),
            ("fr-CH", "fr"),
            ("FR", "fr"),
            ("ko-KR", "ko"),
            ("ko", "ko"),
            ("th-TH", "th"),
            ("th", "th"),
            ("TH", "th"),
        ] {
            assert_eq!(locale_for(system), ui, "{system}");
        }
        for en in [
            "en-US", "", "zhx", "dex", "jav", "frx", "rus", "kok-IN", "thx",
        ] {
            assert_eq!(locale_for(en), "en", "{en}");
        }
    }
}
