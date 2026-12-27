// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A key that works in every program (Windows: `windows/hotkey.rs`): the key as the neutral
//! [`Chord`] and why registering it can fail.

/// A key with its modifiers, in the spelling the app stores shortcuts in (`ctrl-alt-f`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "one flag per modifier key")]
pub struct Chord {
    /// Control is held.
    pub ctrl: bool,
    /// Alt is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
    /// The Windows key is held.
    pub win: bool,
    /// The key's name: `a`, `5`, `f9`, `space`, `delete`...
    pub key: String,
}

impl Chord {
    /// Reads `ctrl-alt-f`, `win-space`, `f9`. `None` when it isn't one keystroke or the key is
    /// one a global key can't be (the function modifier, an unnamed key).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut chord = Self {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: String::new(),
        };
        let mut rest = text;
        loop {
            let (flag, tail) = if let Some(tail) = rest.strip_prefix("ctrl-") {
                (&mut chord.ctrl, tail)
            } else if let Some(tail) = rest.strip_prefix("alt-") {
                (&mut chord.alt, tail)
            } else if let Some(tail) = rest.strip_prefix("shift-") {
                (&mut chord.shift, tail)
            } else if let Some(tail) = rest.strip_prefix("win-") {
                (&mut chord.win, tail)
            } else {
                break;
            };
            *flag = true;
            rest = tail;
        }
        if virtual_key(rest).is_none()
            && let Some(base) = unshifted(rest)
        {
            // The keyboard names Alt+Shift+. by the character Shift made (`alt->`), not by the
            // key; the system registers the `.` key with Shift.
            chord.shift = true;
            base.clone_into(&mut chord.key);
            return Some(chord);
        }
        virtual_key(rest)?;
        rest.clone_into(&mut chord.key);
        Some(chord)
    }

    /// A global key needs Control, Alt or the Windows key: Shift or nothing would take the key
    /// away from every text box.
    #[must_use]
    pub const fn has_command_modifier(&self) -> bool {
        self.ctrl || self.alt || self.win
    }
}

/// The key a character is on with Shift held, on the US layout the key names above follow.
fn unshifted(key: &str) -> Option<&'static str> {
    Some(match key {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        ":" => ";",
        "+" => "=",
        "<" => ",",
        "_" => "-",
        ">" => ".",
        "?" => "/",
        "~" => "`",
        "{" => "[",
        "|" => "\\",
        "}" => "]",
        "\"" => "'",
        _ => return None,
    })
}

/// The Windows virtual-key code of a key name, `None` for a name that has none.
#[must_use]
pub fn virtual_key(key: &str) -> Option<u32> {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return match c {
            'a'..='z' => Some(0x41 + (u32::from(c) - u32::from('a'))),
            '0'..='9' => Some(0x30 + (u32::from(c) - u32::from('0'))),
            ';' => Some(0xBA),
            '=' => Some(0xBB),
            ',' => Some(0xBC),
            '-' => Some(0xBD),
            '.' => Some(0xBE),
            '/' => Some(0xBF),
            '`' => Some(0xC0),
            '[' => Some(0xDB),
            '\\' => Some(0xDC),
            ']' => Some(0xDD),
            '\'' => Some(0xDE),
            _ => None,
        };
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x6F + n);
    }
    Some(match key {
        "space" => 0x20,
        "enter" => 0x0D,
        "tab" => 0x09,
        "escape" => 0x1B,
        "backspace" => 0x08,
        "delete" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        _ => return None,
    })
}

/// Why a global key could not be registered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HotkeyError {
    /// Another program already has this key.
    #[error("another program already uses this key")]
    Taken,
    /// The key isn't one the system can register.
    #[error("the system can't register this key")]
    Unsupported,
    /// The system refused for another reason.
    #[error("{0}")]
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_stored_spelling() {
        let chord = Chord::parse("ctrl-alt-f").unwrap();
        assert!(chord.ctrl && chord.alt && !chord.shift && !chord.win);
        assert_eq!(chord.key, "f");
        let chord = Chord::parse("win-shift-space").unwrap();
        assert!(chord.win && chord.shift && !chord.ctrl);
        assert_eq!(chord.key, "space");
        assert_eq!(Chord::parse("ctrl--").unwrap().key, "-");
        assert!(Chord::parse("f9").is_some_and(|c| !c.has_command_modifier()));
        assert!(Chord::parse("ctrl-k").is_some_and(|c| c.has_command_modifier()));
    }

    /// #1688: the keyboard reports Shift+. as the character `>` with Shift gone; the key to
    /// register is the `.` key with Shift.
    #[test]
    fn a_shifted_symbol_is_its_key_with_shift() {
        for (text, key) in [
            ("alt->", "."),
            ("alt-<", ","),
            ("alt-\"", "'"),
            ("ctrl-alt-?", "/"),
            ("alt-:", ";"),
            ("alt-_", "-"),
            ("alt-+", "="),
            ("alt-~", "`"),
            ("alt-{", "["),
            ("alt-}", "]"),
            ("alt-|", "\\"),
            ("alt-!", "1"),
            ("alt-)", "0"),
        ] {
            let chord = Chord::parse(text);
            assert!(
                chord
                    .as_ref()
                    .is_some_and(|c| c.alt && c.shift && c.key == key),
                "{text}: {chord:?}"
            );
        }
        let plain = Chord::parse("alt-.");
        assert!(plain.is_some_and(|c| !c.shift && c.key == "."));
    }

    #[test]
    fn refuses_what_is_not_one_known_key() {
        assert_eq!(Chord::parse(""), None);
        assert_eq!(Chord::parse("ctrl-"), None);
        assert_eq!(Chord::parse("ctrl-fn-a"), None);
        assert_eq!(Chord::parse("ctrl-nonsense"), None);
        assert_eq!(Chord::parse("ctrl-f25"), None);
    }

    #[test]
    fn names_map_to_virtual_keys() {
        assert_eq!(virtual_key("a"), Some(0x41));
        assert_eq!(virtual_key("z"), Some(0x5A));
        assert_eq!(virtual_key("0"), Some(0x30));
        assert_eq!(virtual_key("f1"), Some(0x70));
        assert_eq!(virtual_key("f12"), Some(0x7B));
        assert_eq!(virtual_key("f24"), Some(0x87));
        assert_eq!(virtual_key("space"), Some(0x20));
        assert_eq!(virtual_key("pagedown"), Some(0x22));
    }
}
