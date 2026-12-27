// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Thunar's custom actions (`uca.xml`), for "More options": read from the file Thunar reads
//! (`$XDG_CONFIG_HOME/Thunar/uca.xml`, else the first of `$XDG_CONFIG_DIRS`), matched to the
//! items as Thunar's `thunar_uca_model_match` matches them and started as Thunar starts them,
//! by the shell with the `%` codes of its command filled in.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::ffi::OsString;

use super::{Entry, Item, Launch, Selection};
use crate::linux::file_manager::file_uri;
use crate::linux::mime::{glob_match, language_of, ref_char};

const DIRECTORIES: u8 = 1;
const AUDIO: u8 = 1 << 1;
const IMAGE: u8 = 1 << 2;
const OTHER: u8 = 1 << 3;
const TEXT: u8 = 1 << 4;
const VIDEO: u8 = 1 << 5;

/// One `<action>` of `uca.xml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Action {
    name: String,
    /// The submenus it is in, outermost first (`<submenu>` is `a/b`).
    submenu: Vec<String>,
    icon: Option<String>,
    command: String,
    /// The file name patterns, one of which each item must match.
    patterns: Vec<String>,
    /// `<range>` as written (`2-5`): how many items it is for.
    range: Option<String>,
    /// The kinds of item it is for (`DIRECTORIES`, ...).
    kinds: u8,
    /// Whether its command takes a list (`%F`, `%D`, `%N`, `%U`): else it is for one item.
    multiple: bool,
}

/// The actions of the file Thunar would read, none without one.
pub(super) fn read(locales: &[String]) -> Vec<Action> {
    crate::linux::xdg::config_dirs()
        .into_iter()
        .find_map(|dir| std::fs::read_to_string(dir.join("Thunar/uca.xml")).ok())
        .map_or_else(Vec::new, |text| parse(&text, locales))
}

/// What an element of an action holds, while it is read.
enum Field {
    Name(Option<String>),
    Icon,
    Submenu,
    Command,
    Patterns,
    Range,
    Unused,
}

/// The actions in `text`, in order, with names in the first of `locales` they have. An action
/// without a name, a command or a kind of item it is for is left out, as it would do nothing.
pub(super) fn parse(text: &str, locales: &[String]) -> Vec<Action> {
    let mut reader = Reader::from_str(text);
    let mut out = Vec::new();
    let mut action: Option<Action> = None;
    // Each name seen: its language, the text.
    let mut names: Vec<(Option<String>, String)> = Vec::new();
    let mut field: Option<Field> = None;
    let mut buf = String::new();
    loop {
        let event = reader.read_event();
        match event {
            Ok(Event::Start(ref e) | Event::Empty(ref e)) => {
                let tag = e.local_name();
                let empty = matches!(event, Ok(Event::Empty(_)));
                match (&mut action, tag.as_ref()) {
                    (None, "action") => {
                        action = Some(Action::default());
                        names.clear();
                    }
                    (Some(a), tag) if field.is_none() => {
                        if let Some(kind) = kind_of(tag) {
                            a.kinds |= kind;
                        }
                        if !empty {
                            field = Some(field_of(tag, e));
                            buf.clear();
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) if field.is_some() => buf.push_str(&t.xml10_content()),
            Ok(Event::CData(c)) if field.is_some() => {
                buf.push_str(&c.into_inner());
            }
            Ok(Event::GeneralRef(r)) if field.is_some() => buf.extend(ref_char(&r)),
            Ok(Event::End(e)) => {
                let tag = e.local_name();
                if tag.as_ref() == "action" {
                    if let Some(done) = action.take().and_then(|a| finish(a, &names, locales)) {
                        out.push(done);
                    }
                } else if let (Some(a), Some(f)) = (&mut action, field.take()) {
                    let value = buf.trim().to_owned();
                    match f {
                        Field::Name(lang) => names.push((lang, value)),
                        Field::Icon => a.icon = Some(value).filter(|v| !v.is_empty()),
                        Field::Submenu => {
                            a.submenu = value
                                .split('/')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .collect();
                        }
                        Field::Command => a.command = value,
                        Field::Patterns => {
                            a.patterns = value
                                .split(';')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .collect();
                        }
                        Field::Range => a.range = Some(value).filter(|v| !v.is_empty()),
                        Field::Unused => {}
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    out
}

fn kind_of(tag: &str) -> Option<u8> {
    Some(match tag {
        "directories" => DIRECTORIES,
        "audio-files" => AUDIO,
        "image-files" => IMAGE,
        "other-files" => OTHER,
        "text-files" => TEXT,
        "video-files" => VIDEO,
        _ => return None,
    })
}

fn field_of(tag: &str, e: &BytesStart<'_>) -> Field {
    match tag {
        "name" => Field::Name(language_of(e)),
        "icon" => Field::Icon,
        "submenu" => Field::Submenu,
        "command" => Field::Command,
        "patterns" => Field::Patterns,
        "range" => Field::Range,
        _ => Field::Unused,
    }
}

/// `action` with its name chosen among `names`: the first language in `locales` it has, else
/// the one without a language.
fn finish(
    mut action: Action,
    names: &[(Option<String>, String)],
    locales: &[String],
) -> Option<Action> {
    let plain = names.iter().find(|(l, _)| l.is_none());
    action.name = locales
        .iter()
        .find_map(|l| names.iter().find(|(lang, _)| lang.as_deref() == Some(l)))
        .or(plain)
        .map(|(_, n)| n.clone())
        .filter(|n| !n.is_empty())?;
    if action.command.is_empty() || action.kinds == 0 {
        return None;
    }
    if action.patterns.is_empty() {
        action.patterns.push("*".to_owned());
    }
    action.multiple = ["%F", "%D", "%N", "%U"]
        .iter()
        .any(|code| action.command.contains(code));
    Some(action)
}

/// What kind of item `item` is to Thunar, from its type (`lineage`'s first).
fn kind(item: &Item, lineage: &[String]) -> u8 {
    if item.is_dir {
        return DIRECTORIES;
    }
    let Some(mime) = lineage.first().map(String::as_str) else {
        return OTHER;
    };
    let (major, sub) = mime.split_once('/').unwrap_or((mime, ""));
    match major {
        "audio" => AUDIO,
        "image" => IMAGE,
        "text" => TEXT,
        "video" => VIDEO,
        "application" => match sub {
            "javascript" | "x-awk" | "x-csh" | "xhtml+xml" | "xml" => TEXT,
            "ogg" => AUDIO,
            _ => OTHER,
        },
        _ => OTHER,
    }
}

impl Action {
    /// Whether it is for `items` (the folder itself for its empty space).
    fn applies(&self, items: &[Item], types: &dyn Fn(&Item) -> Vec<String>) -> bool {
        let n = items.len() as f64;
        let (lower, upper) = self
            .range
            .as_deref()
            .and_then(|r| r.split_once('-'))
            .map_or((n, n), |(lo, hi)| (number(lo), number(hi)));
        // `g_strtod`: the number a text starts with, else 0.
        if n > upper || n < lower || (!self.multiple && items.len() > 1) {
            return false;
        }
        items.iter().all(|item| {
            let name = item
                .path
                .file_name()
                .map_or_else(Default::default, |n| n.to_string_lossy());
            self.kinds & kind(item, &types(item)) != 0
                && self.patterns.iter().any(|p| glob_match(p, &name))
        })
    }

    fn row(&self, selection: &Selection<'_>, items: &[Item]) -> Entry {
        Entry::Action {
            label: self.name.clone(),
            access: None,
            icon: self.icon.clone(),
            launches: vec![Launch {
                line: vec![
                    OsString::from("/bin/sh"),
                    OsString::from("-c"),
                    OsString::from(expand(&self.command, items)),
                ],
                dir: selection.folder.to_path_buf(),
                env: Vec::new(),
                terminal: false,
            }],
        }
    }
}

/// The number `text` starts with, as `g_strtod` reads it; 0 for none.
fn number(text: &str) -> f64 {
    let text = text.trim_start();
    let end = text
        .char_indices()
        .take_while(|(i, c)| c.is_ascii_digit() || *c == '.' || (*i == 0 && "+-".contains(*c)))
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    text[..end].parse().unwrap_or(0.0)
}

/// The rows for `selection`: the actions that apply, in the file's order, those of one
/// `<submenu>` together in it.
pub(super) fn rows(
    actions: &[Action],
    selection: &Selection<'_>,
    types: &dyn Fn(&Item) -> Vec<String>,
) -> Vec<Entry> {
    // A folder's empty space has the actions for the folder, as Thunar's has.
    let background = [selection.folder_item()];
    let items = if selection.background() {
        &background[..]
    } else {
        selection.items
    };
    let mut out = Vec::new();
    for action in actions.iter().filter(|a| a.applies(items, types)) {
        insert(&mut out, &action.submenu, action.row(selection, items));
    }
    out
}

/// `entry` at the end of the submenu `path` of `into`, made as far as it isn't there.
fn insert(into: &mut Vec<Entry>, path: &[String], entry: Entry) {
    let Some((first, rest)) = path.split_first() else {
        into.push(entry);
        return;
    };
    let at = into
        .iter()
        .position(|e| matches!(e, Entry::Submenu { label, .. } if label == first));
    let at = at.unwrap_or_else(|| {
        into.push(Entry::Submenu {
            label: first.clone(),
            children: Vec::new(),
        });
        into.len() - 1
    });
    if let Entry::Submenu { children, .. } = &mut into[at] {
        insert(children, rest, entry);
    }
}

/// `command` with its codes filled in, as Thunar does: the older ones (`%d` and `%D` the
/// folders, `%n` and `%N` the names) first, then `%f`, `%F`, `%u`, `%U`; each put in is quoted
/// for the shell. `%%` is a percent sign, `%i`, `%c` and `%k` (an action has no icon, name or
/// launcher of its own to give) nothing.
fn expand(command: &str, items: &[Item]) -> String {
    let dir = |i: &Item| {
        i.path
            .parent()
            .map_or_else(|| "/".to_owned(), |p| p.to_string_lossy().into_owned())
    };
    let name = |i: &Item| {
        i.path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    };
    let path = |i: &Item| i.path.to_string_lossy().into_owned();
    let uri = |i: &Item| file_uri(&i.path);
    let one = |each: &dyn Fn(&Item) -> String| -> String {
        items.first().map_or_else(String::new, |i| quote(&each(i)))
    };
    let all = |each: &dyn Fn(&Item) -> String| -> String {
        items
            .iter()
            .map(|i| quote(&each(i)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut out = String::new();
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            None | Some('%') => out.push('%'),
            Some('d') => out.push_str(&one(&dir)),
            Some('D') => out.push_str(&all(&dir)),
            Some('n') => out.push_str(&one(&name)),
            Some('N') => out.push_str(&all(&name)),
            Some('f') => out.push_str(&one(&path)),
            Some('F') => out.push_str(&all(&path)),
            Some('u') => out.push_str(&one(&uri)),
            Some('U') => out.push_str(&all(&uri)),
            Some('i' | 'c' | 'k') => {}
            Some(other) => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

/// `text` in single quotes, so a shell reads it back as one word.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// `/etc/xdg/Thunar/uca.xml` of Debian 12's `thunar` 4.18.4, the one Thunar ships: the DTD
    /// as is, the translations cut to a few.
    const DEBIAN_DEFAULT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE actions [
  <!ELEMENT actions (action)+>

  <!ELEMENT action (icon|patterns|name|unique-id|command|description|directories|audio-files|image-files|other-files|text-files|video-files)*>

  <!ELEMENT icon (#PCDATA)>
  <!ELEMENT command (#PCDATA)>
  <!ELEMENT patterns (#PCDATA)>

  <!ELEMENT name (#PCDATA)>
  <!ATTLIST name xml:lang CDATA #IMPLIED>

  <!ELEMENT unique-id (#PCDATA)>

  <!ELEMENT description (#PCDATA)>
  <!ATTLIST description xml:lang CDATA #IMPLIED>

  <!ELEMENT startup-notify EMPTY>

  <!ELEMENT directories EMPTY>
  <!ELEMENT audio-files EMPTY>
  <!ELEMENT image-files EMPTY>
  <!ELEMENT other-files EMPTY>
  <!ELEMENT text-files EMPTY>
  <!ELEMENT video-files EMPTY>
]>
<actions>

  <action>
    <icon>utilities-terminal</icon>
    <patterns>*</patterns>
    <range/>
    <name>Open Terminal Here</name>
    <name xml:lang="de">Terminal hier öffnen</name>
    <name xml:lang="zh_CN">在此打开终端</name>
    <name xml:lang="zh_TW">在此開啟終端機</name>
    <command>exo-open --working-directory %f --launch TerminalEmulator</command>
    <description>Example for a custom action</description>
    <description xml:lang="zh_TW">自訂動作範例</description>
    <startup-notify/>
    <directories/>
  </action>

</actions>
"#;

    /// What Thunar's own editor writes (`thunar_uca_model_save`) for actions a user made: a
    /// submenu, a range, escaped characters, several kinds of file.
    const SAVED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<actions>
<action>
	<icon>package-x-generic</icon>
	<name>Add to archive</name>
	<submenu>Archive/Pack</submenu>
	<unique-id>1664000000000001</unique-id>
	<command>file-roller --add %N</command>
	<description>Pack the selection</description>
	<range>1-9</range>
	<patterns>*</patterns>
	<directories/>
	<audio-files/>
	<image-files/>
	<other-files/>
	<text-files/>
	<video-files/>
</action>
<action>
	<icon>edit-copy</icon>
	<name>Copy path &amp; name</name>
	<submenu>Archive</submenu>
	<unique-id>1664000000000002</unique-id>
	<command>echo %f | xclip -selection clipboard &amp;&amp; notify-send %n</command>
	<description></description>
	<range></range>
	<patterns>*.txt;*.md</patterns>
	<text-files/>
</action>
<action>
	<name>Set as wallpaper</name>
	<unique-id>1664000000000003</unique-id>
	<command>gsettings set org.gnome.desktop.background picture-uri %u</command>
	<description></description>
	<range>2-3</range>
	<patterns>*.png;*.jpg</patterns>
	<image-files/>
</action>
<action>
	<name>No kind</name>
	<command>true</command>
	<patterns>*</patterns>
</action>
</actions>
"#;

    fn item(path: &str, is_dir: bool) -> Item {
        Item {
            path: path.into(),
            is_dir,
        }
    }

    fn types(item: &Item) -> Vec<String> {
        let name = item.path.to_string_lossy();
        let mime = if item.is_dir {
            "inode/directory"
        } else if name.ends_with(".png") {
            "image/png"
        } else if name.ends_with(".txt") {
            "text/plain"
        } else if name.ends_with(".js") {
            "application/javascript"
        } else {
            "application/zip"
        };
        vec![mime.to_owned(), "application/octet-stream".to_owned()]
    }

    fn line(entry: &Entry) -> String {
        match entry {
            Entry::Action { launches, .. } => launches[0].line[2].to_string_lossy().into_owned(),
            other => panic!("not an action: {other:?}"),
        }
    }

    #[test]
    fn the_file_thunar_ships_reads_as_thunar_reads_it() {
        let actions = parse(DEBIAN_DEFAULT, &[]);
        assert_eq!(actions.len(), 1);
        let a = &actions[0];
        assert_eq!(a.name, "Open Terminal Here");
        assert_eq!(a.icon.as_deref(), Some("utilities-terminal"));
        assert_eq!(a.patterns, ["*"]);
        assert_eq!(a.range, None);
        assert_eq!(a.kinds, DIRECTORIES);
        assert!(!a.multiple);
        // The name in the language asked for, the full one a language and a region.
        let tw = ["zh_TW".to_owned(), "zh".to_owned()];
        assert_eq!(parse(DEBIAN_DEFAULT, &tw)[0].name, "在此開啟終端機");
        let hk = ["zh_HK".to_owned(), "zh".to_owned()];
        assert_eq!(parse(DEBIAN_DEFAULT, &hk)[0].name, "Open Terminal Here");
    }

    #[test]
    fn the_default_action_is_for_folders_and_their_empty_space() {
        let actions = parse(DEBIAN_DEFAULT, &[]);
        let folder = Path::new("/home/me/a b");
        let in_space = Selection { items: &[], folder };
        let rows = rows(&actions, &in_space, &types);
        assert_eq!(rows.len(), 1);
        // The folder is `%f`, quoted so its space doesn't split it, run by the shell in it.
        assert_eq!(
            line(&rows[0]),
            "exo-open --working-directory '/home/me/a b' --launch TerminalEmulator"
        );
        let Entry::Action { launches, .. } = &rows[0] else {
            panic!()
        };
        assert_eq!(launches[0].line[..2], ["/bin/sh", "-c"]);
        assert_eq!(launches[0].dir, folder);

        let on_file = [item("/home/me/a b/x.txt", false)];
        let selection = Selection {
            items: &on_file,
            folder,
        };
        assert!(rows_for(&actions, &selection).is_empty());
        let two_folders = [item("/p/d", true), item("/p/e", true)];
        let selection = Selection {
            items: &two_folders,
            folder: Path::new("/p"),
        };
        assert!(
            rows_for(&actions, &selection).is_empty(),
            "no list in the command: one item only"
        );
    }

    fn rows_for(actions: &[Action], selection: &Selection<'_>) -> Vec<Entry> {
        rows(actions, selection, &types)
    }

    #[test]
    fn saved_actions_keep_their_submenus_kinds_ranges_and_entities() {
        let actions = parse(SAVED, &[]);
        // The action that is for no kind of item is dropped.
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0].submenu, ["Archive", "Pack"]);
        assert_eq!(actions[0].range.as_deref(), Some("1-9"));
        assert_eq!(actions[0].kinds, 0b11_1111);
        assert!(actions[0].multiple);
        assert_eq!(actions[1].name, "Copy path & name");
        assert_eq!(
            actions[1].command,
            "echo %f | xclip -selection clipboard && notify-send %n"
        );
        assert_eq!(actions[1].patterns, ["*.txt", "*.md"]);
        assert_eq!(actions[1].range, None);

        let folder = Path::new("/p");
        let text = [item("/p/a.txt", false)];
        let selection = Selection {
            items: &text,
            folder,
        };
        let rows = rows_for(&actions, &selection);
        // "Archive" holds the packing submenu and the copy action, in the file's order.
        assert_eq!(rows.len(), 1);
        let Entry::Submenu { label, children } = &rows[0] else {
            panic!("{rows:?}")
        };
        assert_eq!(label, "Archive");
        assert_eq!(children.len(), 2);
        let Entry::Submenu { children: pack, .. } = &children[0] else {
            panic!()
        };
        assert_eq!(line(&pack[0]), "file-roller --add 'a.txt'");
        assert_eq!(
            line(&children[1]),
            "echo '/p/a.txt' | xclip -selection clipboard && notify-send 'a.txt'"
        );
    }

    #[test]
    fn ranges_and_patterns_limit_the_selection() {
        let actions = parse(SAVED, &[]);
        let wallpaper = |paths: &[&str]| {
            let items: Vec<Item> = paths.iter().map(|p| item(p, false)).collect();
            let selection = Selection {
                items: &items,
                folder: Path::new("/p"),
            };
            actions[2].applies(selection.items, &types)
        };
        // `2-3`, and `%u` takes one item (a list needs `%F` and the like).
        assert!(!wallpaper(&["/p/a.png"]));
        assert!(
            !wallpaper(&["/p/a.png", "/p/b.png"]),
            "no list in the command"
        );
        let mut listed = actions[2].clone();
        listed.multiple = true;
        let two = [item("/p/a.png", false), item("/p/b.png", false)];
        assert!(listed.applies(&two, &types));
        assert!(!listed.applies(&two[..1], &types));
        // Every item must match a pattern and be of a kind it is for.
        let mixed = [item("/p/a.png", false), item("/p/b.txt", false)];
        assert!(!listed.applies(&mixed, &types));
        // `1-`: from one on (an upper limit of 0 is what Thunar reads, so it never applies).
        assert_eq!(number(""), 0.0);
        assert_eq!(number("3x"), 3.0);
        assert_eq!(number(" 12"), 12.0);
    }

    #[test]
    fn kinds_follow_thunars_mime_table() {
        let k = |mime: &str| kind(&item("/x", false), &[mime.to_owned()]);
        assert_eq!(k("audio/flac"), AUDIO);
        assert_eq!(k("video/mp4"), VIDEO);
        assert_eq!(k("image/png"), IMAGE);
        assert_eq!(k("text/x-python"), TEXT);
        assert_eq!(k("application/xml"), TEXT);
        assert_eq!(k("application/ogg"), AUDIO);
        assert_eq!(k("application/pdf"), OTHER);
        assert_eq!(kind(&item("/x", false), &[]), OTHER);
        assert_eq!(kind(&item("/x", true), &[]), DIRECTORIES);
    }

    #[test]
    fn codes_are_filled_in_and_quoted() {
        let items = [item("/p/it's here.txt", false), item("/q/b.txt", false)];
        assert_eq!(expand("a %f", &items), "a '/p/it'\\''s here.txt'");
        assert_eq!(
            expand("a %F", &items),
            "a '/p/it'\\''s here.txt' '/q/b.txt'"
        );
        assert_eq!(expand("%d|%D", &items), "'/p'|'/p' '/q'");
        assert_eq!(
            expand("%n|%N", &items),
            "'it'\\''s here.txt'|'it'\\''s here.txt' 'b.txt'"
        );
        assert_eq!(
            expand("%u|%U", &items[1..]),
            "'file:///q/b.txt'|'file:///q/b.txt'"
        );
        assert_eq!(expand("100%% %i%c%k %z", &items), "100%  %z");
        assert_eq!(expand("x %f", &[]), "x ");
    }
}
