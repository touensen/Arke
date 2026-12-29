// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Names of files in the menu items other programs add, as in `Add to "report.zip"`: cut out of
//! them, so an item is the same one for every file, and so what Arke keeps of a menu on disk
//! holds no name of a file or folder the user has.

use std::path::Path;

/// Stands for a name that was cut out.
const CUT: char = '…';
/// Programs shorten a long name: its first characters, this many, are enough to tell it by.
const SHORTENED: usize = 8;
/// How many of the items a menu is for are looked for in its labels, which name one or two.
const ITEMS: usize = 4;

/// `label` without what is in quotes, usually a file's name.
pub(crate) fn without_quoted(label: &str) -> String {
    between(label, quote_end, |_| "").trim().to_owned()
}

/// The same with the type of a file named there: `Add to "….zip"`. Tells the commands of a program
/// apart that make one kind of file each (#3054).
pub(crate) fn without_quoted_but_type(label: &str) -> String {
    between(label, quote_end, type_of).trim().to_owned()
}

/// What ends the quote that `open` starts, of those [`without_quoted`] knows.
const fn quote_end(open: char) -> Option<char> {
    match open {
        '"' => Some('"'),
        '“' => Some('”'),
        // CJK corner brackets, used in localized labels on zh/ja systems.
        '「' => Some('」'),
        '『' => Some('』'),
        _ => None,
    }
}

/// The extension of the file `name`, with its dot; empty for a name that has none, or whose end
/// only looks like one ("Version 1.2", "Dr. Who").
fn type_of(name: &str) -> &str {
    let Some(dot) = name.rfind('.') else {
        return "";
    };
    let letters = &name[dot + 1..];
    let is_type = letters.chars().all(|c| c.is_ascii_alphanumeric())
        && letters.chars().any(|c| c.is_ascii_alphabetic());
    if is_type { &name[dot..] } else { "" }
}

/// The same for the other quotes there are. Not part of [`without_quoted`], which the commands
/// users pinned are known by.
fn without_other_quoted(label: &str) -> String {
    let closing = |open| match open {
        '«' => Some('»'),
        '„' => Some('“'),
        '‘' => Some('’'),
        '《' => Some('》'),
        _ => None,
    };
    // `'a.txt'`, but not the apostrophe in "Don't": only one that starts a word.
    let parts: Vec<&str> = label.split(" '").collect();
    let mut out = between(parts[0], closing, |_| "");
    for part in &parts[1..] {
        out.push_str(" '");
        if let Some((_, rest)) = part.rsplit_once('\'') {
            out.push(CUT);
            out.push('\'');
            out.push_str(&between(rest, closing, |_| ""));
        } else {
            out.push_str(&between(part, closing, |_| ""));
        }
    }
    out
}

/// `label` with [`CUT`] for what is between two marks, the second of which `closing` gives for the
/// first, and after it what `kept` has of it.
fn between(
    label: &str,
    closing: impl Fn(char) -> Option<char>,
    kept: impl Fn(&str) -> &str,
) -> String {
    let mut out = String::with_capacity(label.len());
    // What ends the part we are in, and where that part starts.
    let mut inside: Option<(char, usize)> = None;
    for (at, c) in label.char_indices() {
        match inside {
            Some((end, start)) if c == end => {
                out.push_str(kept(&label[start..at]));
                out.push(c);
                inside = None;
            }
            Some(_) => {}
            None => {
                out.push(c);
                inside = closing(c).map(|end| (end, at + c.len_utf8()));
                if inside.is_some() {
                    out.push(CUT);
                }
            }
        }
    }
    out
}

/// The names `cut` looks for in the labels of a menu for `paths`: the items' own, with and without
/// their extensions, and that of the folder they are in.
pub(crate) fn of_items<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: Option<&std::ffi::OsStr>| {
        let name = name.map_or_default(|n| n.to_string_lossy().into_owned());
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    };
    for path in paths.into_iter().take(ITEMS) {
        add(path.file_name());
        add(path.file_stem());
        add(path.parent().and_then(Path::file_name));
    }
    names
}

/// `label` without what is in quotes and without any of `names`, an ellipsis in their place. Where
/// a program shortened a long name, what follows its start goes too.
pub(crate) fn cut(label: &str, names: &[String]) -> String {
    let label = without_quoted(&without_other_quoted(label));
    let mut text: Vec<char> = label.chars().collect();
    let names: Vec<Vec<char>> = names.iter().map(|name| name.chars().collect()).collect();
    for name in &names {
        let mut from = 0;
        while let Some(at) = find(&text, name, from, true) {
            text.splice(at..at + name.len(), [CUT]);
            from = at + 1;
        }
    }
    for name in &names {
        if name.len() > SHORTENED
            && let Some(at) = find(&text, &name[..SHORTENED], 0, false)
        {
            text.truncate(at);
            text.push(CUT);
        }
    }
    text.into_iter().collect::<String>().trim().to_owned()
}

/// Where `name` is in `text`, from `from` on, whatever the case, as a word of its own (`whole`) or
/// as the start of one.
fn find(text: &[char], name: &[char], from: usize, whole: bool) -> Option<usize> {
    let last = text.len().checked_sub(name.len())?;
    (from..=last).find(|&at| {
        let end = at + name.len();
        text[at..end].iter().zip(name).all(|(a, b)| same(*a, *b))
            && (at == 0 || parted(text[at - 1], text[at]))
            && (!whole || end == text.len() || parted(text[end - 1], text[end]))
    })
}

fn same(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// Whether a word may end between `a` and `b`. Only plain Latin letters and digits run on:
/// Chinese, Japanese and Korean labels have no spaces around a name.
const fn parted(a: char, b: char) -> bool {
    !(a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    }

    /// A label is the same for every file once the names are out of it, quoted or not, whatever
    /// else the program made of them.
    #[test]
    fn a_files_name_is_cut_out_of_a_label() {
        let report = names(&["report.docx", "report", "work"]);
        for (label, cut_to) in [
            ("Add to \"report.zip\"", "Add to \"…\""),
            ("Add to report.zip", "Add to ….zip"),
            ("Compare Report.docx", "Compare …"),
            ("Extract to work\\report\\", "Extract to …\\…\\"),
            ("加入到report.zip", "加入到….zip"),
            // Not the name: other words that have it inside.
            ("Reporting tools", "Reporting tools"),
            ("Open workspace", "Open workspace"),
        ] {
            assert_eq!(cut(label, &report), cut_to, "{label}");
        }
        let cjk = names(&["報告.docx", "報告"]);
        assert_eq!(cut("加入到報告.zip", &cjk), "加入到….zip");
    }

    /// What is in quotes goes even when it is none of the items' names: a program may name a file
    /// picked before ("Compare to ..."). An apostrophe is no quote.
    #[test]
    fn another_files_name_in_quotes_is_cut_out() {
        for (label, cut_to) in [
            ("Compare to 'old plan.txt'", "Compare to '…'"),
            ("Compare 'a.txt' and 'b.txt' now", "Compare '…' and '…' now"),
            ("Comparer à «vieux.txt»", "Comparer à «…»"),
            ("Compare to ‘old.txt’", "Compare to ‘…’"),
            ("Don't scan", "Don't scan"),
        ] {
            assert_eq!(cut(label, &[]), cut_to, "{label}");
        }
        assert_eq!(without_quoted("Mark 'it'"), "Mark 'it'", "pins stay");
    }

    /// Only a file's type stays of what is in quotes, nothing of its name.
    #[test]
    fn the_type_of_a_quoted_file_is_kept() {
        for (label, kept) in [
            ("Add to \"Argus_0.8.0_x64-setup.zip\"", "Add to \"….zip\""),
            ("添加到 “報告.7z”", "添加到 “….7z”"),
            ("Extract to \"photos\\\"", "Extract to \"…\""),
            ("Open \"Version 1.2\"", "Open \"…\""),
            ("Open \"Dr. Who\"", "Open \"…\""),
            ("Open \"ends.\"", "Open \"…\""),
            ("Properties", "Properties"),
        ] {
            assert_eq!(without_quoted_but_type(label), kept, "{label}");
            assert_eq!(without_quoted(kept), without_quoted(label), "{label}");
        }
    }

    /// A long name is often shortened in a label: nothing of it stays.
    #[test]
    fn a_shortened_name_goes_with_what_follows_it() {
        let long = names(&["quarterly figures 2026.xlsx", "quarterly figures 2026"]);
        assert_eq!(cut("Add to quarterly fig...2026.7z", &long), "Add to …");
        assert_eq!(
            cut("Add to quarterly figures 2026.7z", &long),
            "Add to ….7z"
        );
    }

    /// An ellipsis as a file's name doesn't hang the search.
    #[test]
    fn a_file_named_like_the_mark_is_cut_once() {
        assert_eq!(cut("Open … now", &names(&["…"])), "Open … now");
        assert_eq!(cut("", &names(&["a"])), "");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_names_are_the_items_and_their_folders() {
        let paths = [r"C:\work\a.txt", r"C:\work\b.txt"].map(Path::new);
        assert_eq!(of_items(paths), ["a.txt", "a", "work", "b.txt", "b"]);
        assert!(of_items([Path::new(r"C:\")]).is_empty());
    }
}
