// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File type icons: turns a [`Look`] into an SVG, in full color.
//!
//! They are put together the way Arke's folders are: a few soft flat pieces, a darker one behind a
//! lighter one with a lit upper edge, no outlines, and letters on a flap in front. Every hue has
//! the same lightness, so no type shouts, and the hues are those of the sidebar's places (blue
//! documents, pink pictures, green-blue music, rose videos). Vector drawings are teal, to be told
//! from photos at a glance (#2401).
//!
//! Each picture has two forms in `assets/files`: a small one on a 16 grid with everything on whole
//! pixels, for lists (`<name>-s.svg`), and a large one on a 48 grid (`<name>-l.svg`). They are the
//! same in both themes, like the folders. What differs between formats sharing a picture is left
//! open in the files and filled in here: the tones of the format's color ([`tone`]) as `{body}`,
//! `{deep}` and so on, and its `{letters}`.
//!
//! Letters sit at the top of the flap, clear of the bottom right corner with the badge of the
//! program that opens the file (#280). They are drawn here too (strokes, and 3x5 pixel letters for
//! the small form), so no font is involved and they look the same everywhere.

use std::fmt::Write as _;

use arke_core::file_look::{Art, Look};

use crate::theme;

macro_rules! art {
    ($($variant:ident => $name:literal),* $(,)?) => {
        /// The template of `art`, small or large.
        const fn template(art: Art, small: bool) -> &'static str {
            match (art, small) {
                $(
                    (Art::$variant, true) => include_str!(concat!("../assets/files/", $name, "-s.svg")),
                    (Art::$variant, false) => include_str!(concat!("../assets/files/", $name, "-l.svg")),
                )*
            }
        }

        #[cfg(test)]
        const ARTS: &[Art] = &[$(Art::$variant),*];
    };
}

art![
    Doc => "doc",
    Sheet => "sheet",
    Slides => "slides",
    Pdf => "pdf",
    Text => "text",
    Log => "log",
    Markdown => "markdown",
    Csv => "csv",
    Ebook => "ebook",
    Photo => "photo",
    Raw => "raw",
    Vector => "vector",
    Layers => "layers",
    Video => "video",
    Subtitle => "subtitle",
    Audio => "audio",
    Playlist => "playlist",
    Archive => "archive",
    Disk => "disk",
    Code => "code",
    Data => "data",
    Config => "config",
    Script => "script",
    App => "app",
    Installer => "installer",
    Library => "library",
    Android => "android",
    Font => "font",
    Link => "link",
    Database => "database",
    Mail => "mail",
    Calendar => "calendar",
    Contact => "contact",
    Torrent => "torrent",
    Key => "key",
    Partial => "partial",
    Registry => "registry",
    Model => "model",
    Cad => "cad",
    Unknown => "unknown",
    Blank => "blank",
];

/// `look`'s icon as an SVG, small (lists) or large.
#[must_use]
pub fn svg(look: &Look, small: bool) -> String {
    let mut rest = template(look.art, small);
    let mut out = String::with_capacity(rest.len() + 1024);
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(end) = rest.find('}') else { break };
        match &rest[..end] {
            "letters" if small => pixel_letters(&mut out, look.short.as_str(), &ink(look)),
            "letters" => letters(&mut out, look.label.as_str(), &ink(look)),
            name => out.push_str(&tone(look.color, name)),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// The color of the letters on a flap.
fn ink(look: &Look) -> String {
    // The page of an unknown type has a gray flap whatever its color.
    if look.art == Art::Unknown {
        return "#ffffff".to_owned();
    }
    tone(look.color, "on")
}

/// The tone `name` of a format's color: its hue at the lightness the whole set has for that tone,
/// grayish where the color is.
fn tone(color: u32, name: &str) -> String {
    let (_, chroma, hue) = theme::to_oklch(gpui::rgb(color));
    let strength = (chroma / 0.1).min(1.);
    // Yellow is only yellow when light, so its flap stays light and has dark letters.
    let yellow = (70. ..120.).contains(&hue) && strength > 0.6;
    let (lightness, chroma) = match name {
        "ink" => (0.5, 0.115),
        "deep" => (0.64, 0.118),
        "mid" => (0.755, 0.1),
        "body" => (0.84, 0.072),
        "lip" => (0.925, 0.036),
        "pale" => (0.965, 0.014),
        "band" if yellow => (0.82, 0.135),
        "edge" if yellow => (0.89, 0.1),
        "on" if yellow => (0.36, 0.07),
        "band" => (0.585, 0.128),
        "edge" => (0.68, 0.115),
        // White letters
        _ => (1., 0.),
    };
    let rgb = theme::oklch(lightness, chroma * strength, hue);
    let byte = |v: f32| (v * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(rgb.r), byte(rgb.g), byte(rgb.b))
}

/// A letter's width and strokes on a grid 7 high.
const fn letter(c: char) -> Option<(f32, &'static str)> {
    Some(match c {
        '0' | 'O' => (4.2, "M0 2.1a2.1 2.1 0 0 1 4.2 0V4.9a2.1 2.1 0 0 1-4.2 0z"),
        '1' => (1.7, "M0 1.3 1.7 0V7"),
        '2' => (4., "M.1 1.9C.2-.6 3.9-.6 3.9 1.9C3.9 3.7 0 4.7 0 7H4"),
        '3' => (4., "M.1 0H3.7L1.8 2.7C4.6 2.5 4.7 7 2 7C.9 7 .2 6.4 0 5.5"),
        '4' => (4.2, "M3.1 7V0L0 4.9H4.2"),
        '5' => (4., "M3.7 0H.6L.3 3.1C4.7 1.9 4.9 7 2 7C.9 7 .2 6.5 0 5.6"),
        '6' => (4.1, "M3.3 0C1.2 1 0 2.8 0 4.9a2.05 2.05 0 1 0 .3-1.1"),
        '7' => (3.9, "M0 0H3.9L1.5 7"),
        '8' => (4., "M2 3.3a1.7 1.65 0 1 1 .01 0M2 3.3a2 1.85 0 1 0 .01 0"),
        '9' => (4.1, "M.8 7C2.9 6 4.1 4.2 4.1 2.1a2.05 2.05 0 1 0-.3 1.1"),
        'A' => (4.2, "M0 7 2.1 0 4.2 7M.8 4.8H3.4"),
        'B' => (
            4.,
            "M0 0V7H2.2a1.85 1.85 0 0 0 0-3.7H0M0 3.3H2a1.65 1.65 0 0 0 0-3.3H0",
        ),
        'C' => (4., "M4 1.5A2.05 2.05 0 0 0 0 2.1V4.9A2.05 2.05 0 0 0 4 5.5"),
        'D' => (
            4.1,
            "M0 0V7H1.6A2.5 2.5 0 0 0 4.1 4.5V2.5A2.5 2.5 0 0 0 1.6 0z",
        ),
        'E' => (3.6, "M3.6 0H0V7H3.6M0 3.5H3.1"),
        'F' => (3.5, "M3.5 0H0V7M0 3.6H3"),
        'G' => (
            4.1,
            "M4 1.5A2.05 2.05 0 0 0 0 2.1V4.9A2.05 2.05 0 0 0 4.1 4.9V3.8H2.5",
        ),
        'H' => (4., "M0 0V7M4 0V7M0 3.5H4"),
        'I' => (0.1, "M0 0V7"),
        'J' => (3., "M3 0V5.3A1.5 1.6 0 0 1 0 5.3"),
        'K' => (4., "M0 0V7M3.8 0 0 4.2M1.4 2.7 4 7"),
        'L' => (3.4, "M0 0V7H3.4"),
        'M' => (5., "M0 7V0L2.5 4.2 5 0V7"),
        'N' => (4., "M0 7V0L4 7V0"),
        'P' => (4., "M0 7V0H2a2 2 0 0 1 0 4.1H0"),
        'Q' => (
            4.4,
            "M0 2.1a2.1 2.1 0 0 1 4.2 0V4.9a2.1 2.1 0 0 1-4.2 0zM2.7 5.2 4.4 7.3",
        ),
        'R' => (4.1, "M0 7V0H2a1.95 1.95 0 0 1 0 3.9H0M2.1 3.9 4.1 7"),
        'S' => (
            4.,
            "M3.8 1.4C3.5-.4.2-.5.2 1.8C.2 3.8 4 3.1 4 5.2C4 7.5.2 7.5 0 5.5",
        ),
        'T' => (4., "M0 0H4M2 0V7"),
        'U' => (4.1, "M0 0V4.9a2.05 2.05 0 0 0 4.1 0V0"),
        'V' => (4.2, "M0 0 2.1 7 4.2 0"),
        'W' => (5.8, "M0 0 1.4 7 2.9 1.6 4.4 7 5.8 0"),
        'X' => (4., "M0 0 4 7M4 0 0 7"),
        'Y' => (4., "M0 0 2 3.4 4 0M2 3.4V7"),
        'Z' => (3.9, "M0 0H3.8L0 7H3.9"),
        '+' => (3.4, "M0 3.7H3.4M1.7 2V5.4"),
        '#' => (4.2, "M1.6.4.9 6.6M3.4.4 2.7 6.6M.2 2.4H4.2M0 4.7H4"),
        '{' => (
            1.9,
            "M1.9 0C.6 0 1 1.3 1 2.2S.6 3.5 0 3.5C.6 3.5 1 3.9 1 4.8S.6 7 1.9 7",
        ),
        '}' => (
            1.9,
            "M0 0C1.3 0 .9 1.3.9 2.2S1.3 3.5 1.9 3.5C1.3 3.5.9 3.9.9 4.8S1.3 7 0 7",
        ),
        '<' => (2.8, "M2.8 1.2 0 3.5 2.8 5.8"),
        '>' => (2.8, "M0 1.2 2.8 3.5 0 5.8"),
        '/' => (2.6, "M2.6 0 0 7"),
        _ => return None,
    })
}

/// A letter as 3x5 pixels: an octal digit per row, its bits left to right.
const fn pixels(c: char) -> Option<u32> {
    Some(match c {
        '0' | 'O' => 0o25552,
        '1' => 0o26227,
        '2' => 0o61247,
        '3' => 0o61216,
        '4' => 0o55711,
        '5' => 0o74616,
        '6' => 0o34652,
        '7' => 0o71122,
        '8' => 0o25252,
        '9' => 0o25316,
        'A' => 0o25755,
        'B' => 0o65656,
        'C' => 0o34443,
        'D' => 0o65556,
        'E' => 0o74647,
        'F' => 0o74644,
        'G' => 0o34553,
        'H' => 0o55755,
        'I' => 0o72227,
        'J' => 0o11152,
        'K' => 0o55655,
        'L' => 0o44447,
        'M' => 0o57755,
        'N' => 0o65555,
        'P' => 0o65644,
        'Q' => 0o25563,
        'R' => 0o65655,
        'S' => 0o34216,
        'T' => 0o72222,
        'U' => 0o55557,
        'V' => 0o55552,
        'W' => 0o55775,
        'X' => 0o55255,
        'Y' => 0o55222,
        'Z' => 0o71247,
        '+' => 0o02720,
        '#' => 0o57575,
        '{' => 0o32623,
        '}' => 0o62326,
        '<' => 0o12421,
        '>' => 0o42124,
        '/' => 0o11244,
        _ => return None,
    })
}

/// Space between letters, on the letters' own grid.
const SPACING: f32 = 1.9;

/// How wide `text` is when its letters are `height` high.
fn width(text: &str, height: f32) -> f32 {
    let letters = text.chars().filter_map(letter);
    let (count, sum) = letters.fold((0u8, 0.), |(n, w), (letter, _)| (n + 1, w + letter));
    (sum + SPACING * f32::from(count.saturating_sub(1))) * height / 7.
}

/// Writes `text` on the large form's flap, as large as fits.
fn letters(out: &mut String, text: &str, ink: &str) {
    if text.is_empty() {
        return;
    }
    let height = (25. / width(text, 1.)).min(8.6);
    let scale = height / 7.;
    let (mut x, y) = (24. - width(text, height) / 2., 27.1 - height / 2.);
    let _ = write!(
        out,
        r#"<g fill="none" stroke="{ink}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round">"#
    );
    for (width, strokes) in text.chars().filter_map(letter) {
        let _ = write!(
            out,
            r#"<path transform="translate({x:.2} {y:.2}) scale({scale:.3})" d="{strokes}"/>"#
        );
        x += (width + SPACING) * scale;
    }
    out.push_str("</g>");
}

/// Writes `text` on the small form's flap, on whole pixels.
fn pixel_letters(out: &mut String, text: &str, ink: &str) {
    let letters: Vec<u32> = text.chars().take(3).filter_map(pixels).collect();
    let Some(wide) = (letters.len() * 4).checked_sub(1) else {
        return;
    };
    let _ = write!(out, r#"<path fill="{ink}" d=""#);
    let mut x = 8 - wide / 2;
    for bits in letters {
        for row in 0..5 {
            for column in 0..3 {
                if (bits >> ((4 - row) * 3 + (2 - column))) & 1 == 1 {
                    let _ = write!(out, "M{} {}h1v1h-1z", x + column, 9 + row);
                }
            }
        }
        x += 4;
    }
    out.push_str(r#""/>"#);
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::file_look::{Art, Label};

    fn look(art: Art, label: &str) -> Look {
        Look {
            art,
            label: Label::new(label),
            short: Label::new(&label[..label.len().min(3)]),
            color: 0x2468d8,
            system_first: false,
        }
    }

    /// Every picture fills in completely, in both forms, on its own grid.
    #[test]
    fn every_template_is_filled_in() {
        for &art in ARTS {
            for (small, grid) in [(true, "0 0 16 16"), (false, "0 0 48 48")] {
                for text in ["", "AB", "JAVA"] {
                    let svg = svg(&look(art, text), small);
                    assert!(svg.contains(grid), "{art:?}");
                    assert!(svg.trim_end().ends_with("</svg>"), "{art:?}");
                    assert!(!svg.contains(['{', '}']), "{art:?}: {svg}");
                }
            }
        }
    }

    /// Both letter sets have everything a label may hold.
    #[test]
    fn every_label_character_has_its_letters() {
        for c in (b'A'..=b'Z').chain(b'0'..=b'9').chain(*b"+#{}<>/") {
            let text = char::from(c).to_string();
            assert_eq!(Label::new(&text).as_str(), text);
            assert!(letter(char::from(c)).is_some(), "{text}");
            assert!(pixels(char::from(c)).is_some(), "{text}");
        }
    }

    /// Letters can be read on the flap of every color a format has.
    #[test]
    fn letters_stand_out_on_their_flap() {
        let luminance = |css: &str| {
            let value = u32::from_str_radix(&css[1..], 16).unwrap();
            let channel = |shift: u32| {
                let v = f32::from(((value >> shift) & 0xff) as u8) / 255.;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        for ext in [
            "py", "ipynb", "js", "ts", "tsx", "rs", "go", "c", "h", "cpp", "cs", "java", "kt",
            "php", "rb", "swift", "dart", "lua", "r", "vue", "svelte", "html", "css", "scss",
            "sql", "json", "xml", "yaml", "toml", "bat", "ps1", "sh",
        ] {
            let color = Look::of_extension(ext).unwrap().color;
            let [on, band] = ["on", "band"].map(|name| luminance(&tone(color, name)));
            let contrast = (on.max(band) + 0.05) / (on.min(band) + 0.05);
            assert!(contrast >= 3.5, "{ext}: {contrast}");
        }
    }

    /// The small form's letters stay inside its flap.
    #[test]
    fn three_letters_fit_the_small_flap() {
        let mut out = String::new();
        pixel_letters(&mut out, "WWW", "#000000");
        let xs = out.split('M').skip(1).filter_map(|cell| {
            let x: u32 = cell.split(' ').next()?.parse().ok()?;
            Some(x)
        });
        let xs: Vec<u32> = xs.collect();
        assert!(xs.iter().all(|x| (2..14).contains(x)), "{xs:?}");
    }
}
