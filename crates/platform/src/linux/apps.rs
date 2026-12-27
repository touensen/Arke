// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Applications as the desktop knows them: their `.desktop` entries (the XDG Desktop Entry
//! spec), which of them opens a type of file (`mimeapps.list`, `mimeinfo.cache`), and the
//! command lines that open files with one (`Exec=`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::mime::{MimeDb, OCTET_STREAM};

/// An installed application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntry {
    /// Its desktop file id (`org.gnome.TextEditor.desktop`).
    pub id: String,
    /// Where its entry is.
    pub path: PathBuf,
    /// Its name in the user's language.
    pub name: String,
    /// Its command line, field codes (`%F`) and all.
    pub exec: String,
    /// Its icon: a name in the icon theme, or a file.
    pub icon: Option<String>,
    /// Whether it runs in a terminal.
    pub terminal: bool,
    /// The types it opens, as it declares them.
    pub mime_types: Vec<String>,
    /// Whether application lists show it: not `NoDisplay`, and not hidden from the current
    /// desktop by `OnlyShowIn` / `NotShowIn`. Entries that aren't shown can still be launched.
    pub shown: bool,
}

/// The entry with id `id` (`foo-bar.desktop` may also be `foo/bar.desktop`), from the most
/// important data folder that has it; `None` when none does, or it is hidden or not installed
/// (its `TryExec` program is missing).
pub fn find(id: &str) -> Option<DesktopEntry> {
    let candidates = id_paths(id);
    let path = super::xdg::data_dirs().into_iter().find_map(|dir| {
        let apps = dir.join("applications");
        candidates
            .iter()
            .map(|c| apps.join(c))
            .find(|p| p.is_file())
    })?;
    let text = std::fs::read_to_string(&path).ok()?;
    let entry = parse(&text, id, &path, &locale_keys(&messages_locale()))?;
    Some(entry)
}

/// The app that opens `mime` by default: the user's and the system's `mimeapps.list` choices,
/// then the apps that say they open it, for the type and then for what it is a kind of (a C
/// file opens in a text editor), never one the user removed.
pub fn default_for(db: &MimeDb, mime: &str) -> Option<DesktopEntry> {
    let lists = Lists::read();
    db.lineage(mime)
        .iter()
        .filter(|m| *m != OCTET_STREAM)
        .find_map(|m| lists.candidates(m).into_iter().find_map(|id| find(&id)))
}

/// Every app that opens `mime`, the default first, each once. Text types include the text
/// editors; nothing includes the apps for any file at all. Apps the desktop doesn't list
/// (`NoDisplay`, other desktops') are left out, as GTK's app chooser does, except the one the
/// user's or the system's `mimeapps.list` names as the default.
pub fn all_for(db: &MimeDb, mime: &str) -> Vec<DesktopEntry> {
    let lists = Lists::read();
    let lineage = db.lineage(mime);
    let mut ids: Vec<String> = Vec::new();
    for m in lineage.iter().filter(|m| *m != OCTET_STREAM) {
        for id in lists.candidates(m) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let chosen = lineage
        .iter()
        .filter(|m| *m != OCTET_STREAM)
        .find_map(|m| lists.chosen(m).into_iter().find_map(|id| find(&id)))
        .map(|e| e.id);
    ids.iter()
        .filter_map(|id| find(id))
        .filter(|e| e.shown || chosen.as_deref() == Some(e.id.as_str()))
        .collect()
}

/// The `mimeapps.list` files and `mimeinfo.cache` files, most important first.
struct Lists {
    /// `[Default Applications]`, `[Added Associations]`, `[Removed Associations]` of each
    /// `mimeapps.list`, in order.
    lists: Vec<Sections>,
    /// The `[MIME Cache]` of each `mimeinfo.cache`.
    caches: Vec<Vec<(String, Vec<String>)>>,
}

#[derive(Default)]
struct Sections {
    defaults: Vec<(String, Vec<String>)>,
    added: Vec<(String, Vec<String>)>,
    removed: Vec<(String, Vec<String>)>,
}

impl Lists {
    fn read() -> Self {
        let desktops = super::xdg::current_desktops();
        let names: Vec<String> = desktops
            .iter()
            .map(|d| format!("{d}-mimeapps.list"))
            .chain(["mimeapps.list".to_owned()])
            .collect();
        let config = super::xdg::config_dirs();
        let data: Vec<PathBuf> = super::xdg::data_dirs()
            .into_iter()
            .map(|d| d.join("applications"))
            .collect();
        let lists = config
            .iter()
            .chain(&data)
            .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .map(|text| {
                let section = |name| ini_section(&text, name);
                Sections {
                    defaults: section("Default Applications"),
                    added: section("Added Associations"),
                    removed: section("Removed Associations"),
                }
            })
            .collect();
        let caches = data
            .iter()
            .filter_map(|d| std::fs::read_to_string(d.join("mimeinfo.cache")).ok())
            .map(|text| ini_section(&text, "MIME Cache"))
            .collect();
        Self { lists, caches }
    }

    /// The ids `[Default Applications]` names for `mime`, in order, without the removed ones.
    fn chosen(&self, mime: &str) -> Vec<String> {
        let removed: Vec<&String> = self
            .lists
            .iter()
            .flat_map(|l| &l.removed)
            .filter(|(k, _)| k == mime)
            .flat_map(|(_, ids)| ids)
            .collect();
        self.lists
            .iter()
            .flat_map(|l| &l.defaults)
            .filter(|(k, _)| k == mime)
            .flat_map(|(_, ids)| ids.iter().cloned())
            .filter(|id| !removed.contains(&id))
            .collect()
    }

    /// The ids that may open `mime`, in order of preference; not yet checked for being
    /// installed.
    fn candidates(&self, mime: &str) -> Vec<String> {
        let of = |section: &[(String, Vec<String>)]| -> Vec<String> {
            section
                .iter()
                .filter(|(k, _)| k == mime)
                .flat_map(|(_, ids)| ids.iter().cloned())
                .collect()
        };
        let removed: Vec<String> = self.lists.iter().flat_map(|l| of(&l.removed)).collect();
        let ordered = self
            .lists
            .iter()
            .flat_map(|l| of(&l.defaults))
            .chain(self.lists.iter().flat_map(|l| of(&l.added)))
            .chain(self.caches.iter().flat_map(|c| of(c)));
        let mut out: Vec<String> = Vec::new();
        for id in ordered {
            if !removed.contains(&id) && !out.contains(&id) {
                out.push(id);
            }
        }
        out
    }
}

/// The `key=a;b;` lines of the `[name]` group.
fn ini_section(text: &str, name: &str) -> Vec<(String, Vec<String>)> {
    let header = format!("[{name}]");
    let mut inside = false;
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == header;
            continue;
        }
        if !inside || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let ids = value.split(';').map(str::trim).filter(|v| !v.is_empty());
            out.push((key.trim().to_owned(), ids.map(str::to_owned).collect()));
        }
    }
    out
}

/// Where an entry with this id may be under an `applications` folder: as named, then with
/// dashes as folders (`kde4-kate.desktop` in `kde4/`).
fn id_paths(id: &str) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from(id)];
    for (at, _) in id.match_indices('-') {
        out.push(Path::new(&id[..at]).join(&id[at + 1..]));
    }
    out
}

/// The POSIX locale messages are shown in (`zh_TW.UTF-8`), empty for none.
pub(super) fn messages_locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
        .unwrap_or_default()
}

/// The `Name[...]` suffixes to look for, best first, as the spec matches them: `sr_RS@latin`
/// gives `sr_RS@latin`, `sr_RS`, `sr@latin`, `sr`.
pub(super) fn locale_keys(posix: &str) -> Vec<String> {
    let (base, modifier) = match posix.split_once('@') {
        Some((b, m)) => (b, Some(m)),
        None => (posix, None),
    };
    let base = base.split('.').next().unwrap_or_default();
    if base.is_empty() || base == "C" || base == "POSIX" {
        return Vec::new();
    }
    let lang = base.split('_').next().unwrap_or(base);
    let mut keys = Vec::new();
    if let Some(m) = modifier {
        keys.push(format!("{base}@{m}"));
    }
    keys.push(base.to_owned());
    if let Some(m) = modifier.filter(|_| lang != base) {
        keys.push(format!("{lang}@{m}"));
    }
    if lang != base {
        keys.push(lang.to_owned());
    }
    keys
}

/// The entry in the file at `path` (one that isn't installed, say dropped from elsewhere) with
/// text `text`, named by its file name.
pub fn parse_file(text: &str, path: &Path) -> Option<DesktopEntry> {
    let id = path.file_name()?.to_string_lossy();
    parse(text, &id, path, &locale_keys(&messages_locale()))
}

/// The `[Desktop Entry]` group of an entry; `None` for one that isn't an installed application
/// (`Hidden`, another `Type`, a missing `TryExec`, no `Exec`).
fn parse(text: &str, id: &str, path: &Path, locales: &[String]) -> Option<DesktopEntry> {
    let translate =
        |domain: &str, message: &str| super::gettext::translate(domain, locales, message);
    parse_with(
        text,
        id,
        path,
        locales,
        &super::xdg::current_desktops(),
        &translate,
    )
}

/// Whether a list shows an entry in the session of `desktops` (lowercase): as GLib decides,
/// `OnlyShowIn` must name one of them and `NotShowIn` none. Without a named desktop it can't
/// tell, and shows the entry.
fn shown_in(only: &[String], not: &[String], desktops: &[String]) -> bool {
    let named = |list: &[String], d: &String| list.iter().any(|n| n.eq_ignore_ascii_case(d));
    if desktops.is_empty() {
        return true;
    }
    if !only.is_empty() && !desktops.iter().any(|d| named(only, d)) {
        return false;
    }
    !desktops.iter().any(|d| named(not, d))
}

/// `parse` with the desktops and the gettext lookup (domain, then English text, gives the
/// translation) given.
fn parse_with(
    text: &str,
    id: &str,
    path: &Path,
    locales: &[String],
    desktops: &[String],
    translate: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<DesktopEntry> {
    let mut inside = false;
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
            continue;
        }
        if inside
            && !line.starts_with('#')
            && let Some((k, v)) = line.split_once('=')
        {
            fields.push((k.trim(), v.trim()));
        }
    }
    let get = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| unescape(v))
    };
    // Ubuntu and Mint keep the translations in language packs; the entry names their domain.
    let domain = get("X-Ubuntu-Gettext-Domain")
        .or_else(|| get("X-GNOME-Gettext-Domain"))
        .filter(|d| !d.is_empty());
    let localized = |key: &str| {
        locales
            .iter()
            .find_map(|l| get(&format!("{key}[{l}]")))
            .or_else(|| {
                let plain = get(key)?;
                let translated = domain.as_deref().and_then(|d| translate(d, &plain));
                Some(translated.unwrap_or(plain))
            })
    };
    let yes = |key: &str| get(key).is_some_and(|v| v == "true");
    let list = |key: &str| -> Vec<String> {
        get(key).map_or_else(Vec::new, |v| {
            v.split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
    };
    if yes("Hidden") || get("Type").is_some_and(|t| t != "Application") {
        return None;
    }
    if let Some(program) = get("TryExec")
        && find_program(&program).is_none()
    {
        return None;
    }
    Some(DesktopEntry {
        id: id.to_owned(),
        path: path.to_path_buf(),
        name: localized("Name")?,
        exec: get("Exec")?,
        icon: get("Icon").filter(|i| !i.is_empty()),
        terminal: yes("Terminal"),
        mime_types: get("MimeType").map_or_else(Vec::new, |m| {
            m.split(';')
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        }),
        shown: !yes("NoDisplay") && shown_in(&list("OnlyShowIn"), &list("NotShowIn"), desktops),
    })
}

/// A value's escapes: `\s`, `\n`, `\t`, `\r`, `\\`.
pub(super) fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Where `program` is: itself when it has a slash, else the first of `$PATH` that has it as an
/// executable file.
pub fn find_program(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let runnable = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        let path = PathBuf::from(program);
        return runnable(&path).then_some(path);
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|p| runnable(p))
}

/// The command lines that open `files` with `entry`: one for them all when its `Exec` takes a
/// list (`%F`, `%U`), else one per file. Each line is the program, then its arguments.
pub fn command_lines(entry: &DesktopEntry, files: &[PathBuf]) -> Vec<Vec<OsString>> {
    let Some(words) = split_exec(&entry.exec) else {
        return Vec::new();
    };
    let takes_list = words.iter().any(|w| w == "%F" || w == "%U");
    let takes_one = words.iter().any(|w| w.contains("%f") || w.contains("%u"));
    if takes_list || files.is_empty() {
        return vec![expand(&words, entry, files, None)];
    }
    files
        .iter()
        .map(|file| {
            let mut line = expand(&words, entry, files, Some(file));
            // No field code for a file: it goes at the end, as GLib does.
            if !takes_one {
                line.push(file.clone().into_os_string());
            }
            line
        })
        .collect()
}

/// `words` with their field codes filled in: `%F`/`%U` all of `files`, `%f`/`%u` `one`, `%i`
/// the icon, `%c` the name, `%k` the entry's file. Local files go as paths, which the spec
/// allows for URLs too.
fn expand(
    words: &[String],
    entry: &DesktopEntry,
    files: &[PathBuf],
    one: Option<&PathBuf>,
) -> Vec<OsString> {
    let mut out = Vec::new();
    for word in words {
        match word.as_str() {
            "%F" | "%U" => out.extend(files.iter().map(|f| f.clone().into_os_string())),
            "%i" => {
                if let Some(icon) = &entry.icon {
                    out.push("--icon".into());
                    out.push(icon.into());
                }
            }
            _ => {
                let mut text = OsString::new();
                let mut chars = word.chars();
                let mut dropped = false;
                while let Some(c) = chars.next() {
                    if c != '%' {
                        text.push(c.to_string());
                        continue;
                    }
                    match chars.next() {
                        Some('%') => text.push("%"),
                        Some('f' | 'u') => match one {
                            Some(f) => text.push(f),
                            None => dropped = true,
                        },
                        Some('c') => text.push(&entry.name),
                        Some('k') => text.push(&entry.path),
                        // Deprecated and unknown codes are dropped.
                        _ => {}
                    }
                }
                // A word that was only a file code, with no file, isn't an empty argument.
                if !(dropped && text.is_empty()) {
                    out.push(text);
                }
            }
        }
    }
    out
}

/// `Exec`'s words, quoting undone as the spec says: double quotes group, and inside them `\`
/// escapes `"`, `` ` ``, `$` and `\`. `None` for an unclosed quote.
fn split_exec(exec: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => word.push(chars.next()?),
                        other => word.push(other),
                    }
                }
            }
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        DesktopEntry, command_lines, ini_section, locale_keys, parse, parse_with, shown_in,
        split_exec,
    };

    const EDITOR: &str = "\
[Desktop Entry]
Name=Text Editor
Name[zh_TW]=文字編輯器
Name[sr@latin]=Uređivač
Exec=gnome-text-editor %U
Icon=org.gnome.TextEditor
MimeType=text/plain;application/x-zerosize;
Type=Application

[Desktop Action new-window]
Name=New Window
Exec=gnome-text-editor --new-window
";

    fn entry(exec: &str) -> DesktopEntry {
        DesktopEntry {
            id: "app.desktop".into(),
            path: "/usr/share/applications/app.desktop".into(),
            name: "App".into(),
            exec: exec.into(),
            icon: Some("app".into()),
            terminal: false,
            mime_types: Vec::new(),
            shown: true,
        }
    }

    fn files() -> Vec<PathBuf> {
        vec!["/home/me/a b.txt".into(), "/home/me/c.txt".into()]
    }

    #[test]
    fn entries_read_their_own_group_in_the_users_language() {
        let path = Path::new("/usr/share/applications/org.gnome.TextEditor.desktop");
        let parsed = |locale: &str| {
            parse(
                EDITOR,
                "org.gnome.TextEditor.desktop",
                path,
                &locale_keys(locale),
            )
            .unwrap()
        };
        let editor = parsed("zh_TW.UTF-8");
        assert_eq!(editor.name, "文字編輯器");
        assert_eq!(editor.exec, "gnome-text-editor %U");
        assert_eq!(editor.mime_types, ["text/plain", "application/x-zerosize"]);
        assert_eq!(parsed("sr_RS.UTF-8@latin").name, "Uređivač");
        assert_eq!(parsed("de_DE.UTF-8").name, "Text Editor");
        assert_eq!(parsed("C").name, "Text Editor");
        let hidden = EDITOR.replace("Type=Application", "Hidden=true");
        assert_eq!(parse(&hidden, "x.desktop", path, &[]), None);
    }

    #[test]
    fn names_without_a_translation_come_from_the_gettext_domain() {
        let text = "[Desktop Entry]\nName=Image Viewer\nName[de]=Bildbetrachter\n\
                    Exec=eog %U\nType=Application\nX-Ubuntu-Gettext-Domain=eog\n";
        let path = Path::new("/usr/share/applications/org.gnome.eog.desktop");
        let catalog = |domain: &str, message: &str| {
            (domain == "eog" && message == "Image Viewer").then(|| "影像檢視器".to_owned())
        };
        let name = |locale: &str, text: &str| {
            parse_with(
                text,
                "org.gnome.eog.desktop",
                path,
                &locale_keys(locale),
                &[],
                &catalog,
            )
            .unwrap()
            .name
        };
        assert_eq!(name("zh_TW.UTF-8", text), "影像檢視器");
        // A translation in the file wins; no domain means no lookup.
        assert_eq!(name("de_DE.UTF-8", text), "Bildbetrachter");
        let gnome = text.replace("X-Ubuntu-Gettext-Domain", "X-GNOME-Gettext-Domain");
        assert_eq!(name("zh_TW.UTF-8", &gnome), "影像檢視器");
        let plain = text.replace("X-Ubuntu-Gettext-Domain=eog\n", "");
        assert_eq!(name("zh_TW.UTF-8", &plain), "Image Viewer");
        let other = text.replace("=eog\n", "=other\n");
        assert_eq!(name("zh_TW.UTF-8", &other), "Image Viewer");
    }

    #[test]
    fn entries_the_desktop_does_not_list_are_not_shown() {
        let path = Path::new("/usr/share/applications/a.desktop");
        let no = |_: &str, _: &str| None;
        let shown = |extra: &str, desktops: &[&str]| {
            let text = format!("[Desktop Entry]\nName=A\nExec=a\nType=Application\n{extra}\n");
            let desktops: Vec<String> = desktops.iter().map(|d| (*d).to_owned()).collect();
            parse_with(&text, "a.desktop", path, &[], &desktops, &no)
                .unwrap()
                .shown
        };
        assert!(shown("", &["gnome"]));
        assert!(!shown("NoDisplay=true", &["gnome"]));
        assert!(shown("NoDisplay=false", &["gnome"]));
        assert!(shown("OnlyShowIn=GNOME;Unity;", &["ubuntu", "gnome"]));
        assert!(!shown("OnlyShowIn=KDE;", &["ubuntu", "gnome"]));
        assert!(!shown("NotShowIn=GNOME;", &["ubuntu", "gnome"]));
        assert!(shown("NotShowIn=KDE;", &["gnome"]));
        assert!(shown("OnlyShowIn=KDE;", &[]));
        assert!(shown_in(&[], &[], &[]));
    }

    #[test]
    fn locales_match_as_the_spec_says() {
        assert_eq!(
            locale_keys("sr_RS.UTF-8@latin"),
            ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]
        );
        assert_eq!(locale_keys("zh_TW.UTF-8"), ["zh_TW", "zh"]);
        assert_eq!(locale_keys("ja"), ["ja"]);
        assert!(locale_keys("C.UTF-8").is_empty());
    }

    #[test]
    fn exec_lines_take_the_files_as_they_ask() {
        let lines = |exec: &str| command_lines(&entry(exec), &files());
        assert_eq!(
            lines("app %F"),
            [vec!["app", "/home/me/a b.txt", "/home/me/c.txt"]]
        );
        assert_eq!(
            lines("app --open=%f"),
            [
                vec!["app", "--open=/home/me/a b.txt"],
                vec!["app", "--open=/home/me/c.txt"]
            ]
        );
        // No code: each file at the end.
        assert_eq!(
            lines("app -x"),
            [
                vec!["app", "-x", "/home/me/a b.txt"],
                vec!["app", "-x", "/home/me/c.txt"]
            ]
        );
        assert_eq!(
            lines("app %i %c %% %d %U")[0][..5],
            ["app", "--icon", "app", "App", "%"]
        );
        assert_eq!(command_lines(&entry("app %u"), &[]), [vec!["app"]]);
    }

    #[test]
    fn exec_quoting_is_undone() {
        assert_eq!(
            split_exec(r#"sh -c "echo \"hi\" \$HOME \\ \`x\`" %f"#).unwrap(),
            ["sh", "-c", r#"echo "hi" $HOME \ `x`"#, "%f"]
        );
        assert_eq!(
            split_exec(r#""/opt/My App/run"  --a"#).unwrap(),
            ["/opt/My App/run", "--a"]
        );
        assert_eq!(split_exec(r#"app "unclosed"#), None);
    }

    #[test]
    fn mimeapps_sections_list_their_ids() {
        let text = "[Default Applications]\ntext/plain=a.desktop;b.desktop\n\
                    [Added Associations]\ntext/plain=c.desktop;\nimage/png=d.desktop\n";
        assert_eq!(
            ini_section(text, "Default Applications"),
            [(
                "text/plain".to_owned(),
                vec!["a.desktop".to_owned(), "b.desktop".to_owned()]
            )]
        );
        assert_eq!(ini_section(text, "Added Associations").len(), 2);
        assert!(ini_section(text, "Removed Associations").is_empty());
    }
}
