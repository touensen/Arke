// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other file managers add to their menus, for Arke's "More options" on Linux: KDE's
//! service menus (Dolphin's), Nemo's actions (Cinnamon's), Thunar's custom actions (`thunar.rs`),
//! Caja's FileManager-Actions (`caja.rs`) and the scripts of GNOME Files, Nemo and Caja. Each
//! kind is read from the folders its file manager reads, matched to the items as it matches them
//! and started with them as it starts them.
//!
//! [`Catalog::read`] reads the files (and checks what they need installed); [`Catalog::menu`]
//! matches them to a selection, or to a folder's empty space, and gives the rows with the command
//! lines each would run.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

mod caja;
mod thunar;

use super::apps::{self, DesktopEntry};
use super::file_manager::file_uri;
use super::mime::glob_match;

/// An item a menu is for: a file or folder, and which.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Its absolute path.
    pub path: PathBuf,
    /// Whether it is a folder.
    pub is_dir: bool,
}

/// What a menu is for: the selected items in `folder`, or with none, `folder`'s empty space.
#[derive(Clone, Copy, Debug)]
pub struct Selection<'a> {
    /// The selected items; empty for the folder's own menu.
    pub items: &'a [Item],
    /// The folder shown.
    pub folder: &'a Path,
}

impl Selection<'_> {
    const fn background(&self) -> bool {
        self.items.is_empty()
    }

    fn folder_item(&self) -> Item {
        Item {
            path: self.folder.to_path_buf(),
            is_dir: true,
        }
    }
}

/// A row of the menu [`Catalog::menu`] gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A command: what it starts when chosen.
    Action {
        /// Its text, without an access key marker.
        label: String,
        /// Its access key and where it is in `label` (byte offset), when it has one.
        access: Option<(char, usize)>,
        /// Its icon's theme name.
        icon: Option<String>,
        /// The programs it starts, in order.
        launches: Vec<Launch>,
    },
    /// A submenu.
    Submenu {
        /// Its text.
        label: String,
        /// Its rows.
        children: Vec<Self>,
    },
    /// A line between groups.
    Separator,
}

/// A program to start: its command line, in a folder, with variables of its own, in a terminal
/// or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// The program, then its arguments.
    pub line: Vec<OsString>,
    /// The folder it starts in.
    pub dir: PathBuf,
    /// Environment variables added for it.
    pub env: Vec<(String, OsString)>,
    /// Whether it runs in a terminal.
    pub terminal: bool,
}

/// How the conditions that ask the running system are answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Asked: whether a bus name has an owner, a program's exit code. Not for the UI thread.
    Ask,
    /// Taken to hold, for a quick answer to whether there may be anything at all.
    Assume,
}

/// The actions installed, as read once.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    kde: Vec<ServiceMenu>,
    nemo: Vec<NemoAction>,
    thunar: Vec<thunar::Action>,
    caja: Vec<caja::Node>,
    scripts: Vec<Script>,
}

impl Catalog {
    /// Reads every kind from its folders. Reads files: not on the UI thread.
    pub fn read() -> Self {
        let locales = apps::locale_keys(&apps::messages_locale());
        let installed = |program: &str| apps::find_program(program).is_some();
        let data = super::xdg::data_dirs();
        let home = super::xdg::data_home();
        let config_home = super::xdg::config_home();
        let own = |dir: &Path| home.as_deref().is_some_and(|h| dir.starts_with(h));

        let mut kde = Vec::new();
        let kde_dirs = data.iter().flat_map(|d| {
            [
                d.join("kio/servicemenus"),
                d.join("kservices5/ServiceMenus"),
            ]
        });
        for (path, text) in files_in(kde_dirs, "desktop") {
            // Plasma runs the user's own only when they are marked executable, as a script is.
            if own(&path) && !is_executable(&path) {
                continue;
            }
            kde.extend(parse_service_menu(&text, &path, &locales, &installed));
        }

        let mut nemo = Vec::new();
        for (path, text) in files_in(data.iter().map(|d| d.join("nemo/actions")), "nemo_action") {
            nemo.extend(parse_nemo_action(&text, &path, &locales, &installed));
        }

        let thunar = thunar::read(&locales);
        let caja = caja::read(&locales, &installed);

        let scripts = read_all_scripts(&script_dirs(home.as_deref(), config_home.as_deref()));
        Self {
            kde,
            nemo,
            thunar,
            caja,
            scripts,
        }
    }

    /// Whether nothing is installed at all.
    pub fn is_empty(&self) -> bool {
        self.kde.is_empty()
            && self.nemo.is_empty()
            && self.thunar.is_empty()
            && self.caja.is_empty()
            && self.scripts.is_empty()
    }

    /// The rows for `selection`: KDE's, Nemo's, Thunar's, Caja's, then the scripts under
    /// `scripts_label`, apart.
    /// `types` gives an item's type and what it is a kind of (`MimeDb::lineage`).
    pub fn menu(
        &self,
        selection: &Selection<'_>,
        types: &dyn Fn(&Item) -> Vec<String>,
        probe: Probe,
        scripts_label: &str,
    ) -> Vec<Entry> {
        let mut out = kde_rows(&self.kde, selection, types, probe);
        let nemo: Vec<Entry> = self
            .nemo
            .iter()
            .filter(|a| a.applies(selection, types, probe))
            .map(|a| a.row(selection))
            .collect();
        if !nemo.is_empty() {
            out.push(Entry::Separator);
            out.extend(nemo);
        }
        for rows in [
            thunar::rows(&self.thunar, selection, types),
            caja::rows(&self.caja, selection, types, probe),
        ] {
            if !rows.is_empty() {
                out.push(Entry::Separator);
                out.extend(rows);
            }
        }
        if !self.scripts.is_empty() {
            out.push(Entry::Separator);
            out.push(Entry::Submenu {
                label: scripts_label.to_owned(),
                children: script_rows(&self.scripts, selection),
            });
        }
        tidy(out)
    }
}

/// Without separators at the ends or two in a row.
fn tidy(entries: Vec<Entry>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let line = entry == Entry::Separator;
        if line && out.last().is_none_or(|e| *e == Entry::Separator) {
            continue;
        }
        out.push(entry);
    }
    if out.last() == Some(&Entry::Separator) {
        out.pop();
    }
    out
}

/// The files named `*.ext` in `dirs`, as text, ordered by name; of two with one name, the one
/// in the earlier folder (the user's own before the system's).
fn files_in(dirs: impl Iterator<Item = PathBuf>, ext: &str) -> Vec<(PathBuf, String)> {
    let mut found: Vec<(OsString, PathBuf)> = Vec::new();
    for dir in dirs {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.extension().is_some_and(|e| e == ext) && !found.iter().any(|(n, _)| *n == name)
            {
                found.push((name, path));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
        .into_iter()
        .filter_map(|(_, path)| Some((path.clone(), std::fs::read_to_string(&path).ok()?)))
        .collect()
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The groups of a desktop-entry-style file, in order: each `[name]` and its `key=value` lines.
fn groups(text: &str) -> Vec<(&str, Vec<(&str, &str)>)> {
    let mut out: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push((name, Vec::new()));
        } else if !line.starts_with('#')
            && let Some((key, value)) = line.split_once('=')
            && let Some((_, fields)) = out.last_mut()
        {
            fields.push((key.trim(), value.trim()));
        }
    }
    out
}

/// The keys of one group, looked up as the desktop entry spec says.
struct Group<'a> {
    fields: &'a [(&'a str, &'a str)],
    locales: &'a [String],
    /// The gettext domain that holds the translations a language pack took out of the file.
    domain: Option<String>,
}

impl Group<'_> {
    fn get(&self, key: &str) -> Option<String> {
        self.fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| apps::unescape(v))
    }

    fn localized(&self, key: &str) -> Option<String> {
        self.locales
            .iter()
            .find_map(|l| self.get(&format!("{key}[{l}]")))
            .or_else(|| {
                let plain = self.get(key)?;
                let translated = self
                    .domain
                    .as_deref()
                    .and_then(|d| super::gettext::translate(d, self.locales, &plain));
                Some(translated.unwrap_or(plain))
            })
    }

    fn yes(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }

    /// A `a;b;` list, without empty parts.
    fn list(&self, key: &str) -> Vec<String> {
        self.get(key).map_or_else(Vec::new, |v| {
            v.split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
    }

    fn number(&self, key: &str) -> Option<usize> {
        self.get(key)?.trim().trim_end_matches(';').parse().ok()
    }
}

fn group<'a>(
    all: &'a [(&'a str, Vec<(&'a str, &'a str)>)],
    name: &str,
    locales: &'a [String],
) -> Option<Group<'a>> {
    // The domain is named in the main group; an action group takes it from there.
    let domain = ["Desktop Entry", name].iter().find_map(|n| {
        let (_, fields) = all.iter().find(|(g, _)| g == n)?;
        ["X-Ubuntu-Gettext-Domain", "X-GNOME-Gettext-Domain"]
            .iter()
            .find_map(|key| fields.iter().find(|(k, _)| k == key))
            .map(|(_, v)| (*v).to_owned())
            .filter(|v| !v.is_empty())
    });
    all.iter()
        .find(|(n, _)| *n == name)
        .map(|(_, fields)| Group {
            fields,
            locales,
            domain,
        })
}

// KDE's service menus.

/// A `.desktop` file of `kio/servicemenus`: actions for files of some types.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ServiceMenu {
    file: PathBuf,
    mime_types: Vec<String>,
    excluded: Vec<String>,
    submenu: Option<String>,
    min: Option<usize>,
    max: Option<usize>,
    required: Vec<usize>,
    protocols: Vec<String>,
    show_if_running: Option<String>,
    show_if_call: Option<String>,
    /// Its actions in order; `None` for `_SEPARATOR_`.
    actions: Vec<Option<KdeAction>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct KdeAction {
    name: String,
    icon: Option<String>,
    exec: String,
    terminal: bool,
}

/// The service menu in `text`, the file at `path`; `None` when it is hidden, not a service,
/// needs a program that isn't `installed`, or has no action that can run.
fn parse_service_menu(
    text: &str,
    path: &Path,
    locales: &[String],
    installed: &dyn Fn(&str) -> bool,
) -> Option<ServiceMenu> {
    let all = groups(text);
    let main = group(&all, "Desktop Entry", locales)?;
    if main.yes("Hidden") || main.get("Type").is_some_and(|t| t != "Service") {
        return None;
    }
    if main.get("TryExec").is_some_and(|p| !installed(&p)) {
        return None;
    }
    let actions: Vec<Option<KdeAction>> = main
        .list("Actions")
        .iter()
        .filter_map(|id| {
            if id == "_SEPARATOR_" {
                return Some(None);
            }
            let action = group(&all, &format!("Desktop Action {id}"), locales)?;
            if action.yes("NoDisplay") || action.get("TryExec").is_some_and(|p| !installed(&p)) {
                return None;
            }
            Some(Some(KdeAction {
                name: action.localized("Name")?,
                icon: action.get("Icon").filter(|i| !i.is_empty()),
                exec: action.get("Exec")?,
                terminal: action.yes("Terminal"),
            }))
        })
        .collect();
    if actions.iter().all(Option::is_none) {
        return None;
    }
    // A list apart by commas (`smb,sftp`), or the older one-protocol key.
    let protocols: Vec<String> = ["X-KDE-Protocols", "X-KDE-Protocol"]
        .iter()
        .filter_map(|key| main.get(key))
        .flat_map(|v| {
            v.split([',', ';'])
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    Some(ServiceMenu {
        file: path.to_path_buf(),
        mime_types: main.list("MimeType"),
        excluded: main.list("X-KDE-ExcludeMimeTypes"),
        submenu: main.localized("X-KDE-Submenu").filter(|s| !s.is_empty()),
        min: main.number("X-KDE-MinNumberOfUrls"),
        max: main.number("X-KDE-MaxNumberOfUrls"),
        required: main
            .list("X-KDE-RequiredNumberOfUrls")
            .iter()
            .filter_map(|n| n.parse().ok())
            .collect(),
        protocols,
        show_if_running: main.get("X-KDE-ShowIfRunning").filter(|s| !s.is_empty()),
        show_if_call: main.get("X-KDE-ShowIfDBusCall").filter(|s| !s.is_empty()),
        actions,
    })
}

/// Whether a KDE type pattern takes an item whose type and kinds are `lineage`: `all/all` takes
/// everything, `all/allfiles` every file, `image/*` every image.
fn kde_type_matches(pattern: &str, item: &Item, lineage: &[String]) -> bool {
    match pattern {
        "all/all" => true,
        "all/allfiles" => !item.is_dir,
        _ => match pattern.strip_suffix("/*") {
            Some(major) => lineage
                .iter()
                .any(|m| m.split_once('/').is_some_and(|(top, _)| top == major)),
            None => lineage.iter().any(|m| m == pattern),
        },
    }
}

impl ServiceMenu {
    /// Whether it is for `items` (the folder itself for its empty space), as Dolphin decides.
    fn applies(&self, items: &[Item], types: &dyn Fn(&Item) -> Vec<String>, probe: Probe) -> bool {
        let n = items.len();
        if self.min.is_some_and(|m| n < m)
            || self.max.is_some_and(|m| n > m)
            || (!self.required.is_empty() && !self.required.contains(&n))
        {
            return false;
        }
        if !self.protocols.is_empty() && !self.protocols.iter().any(|p| p == "file") {
            return false;
        }
        let fits = items.iter().all(|item| {
            let lineage = types(item);
            self.mime_types
                .iter()
                .any(|p| kde_type_matches(p, item, &lineage))
                && !self
                    .excluded
                    .iter()
                    .any(|p| kde_type_matches(p, item, &lineage))
        });
        if !fits || probe == Probe::Assume {
            return fits;
        }
        if let Some(name) = &self.show_if_running
            && !bus::has_owner(name)
        {
            return false;
        }
        if let Some(call) = &self.show_if_call {
            let uris: Vec<String> = items.iter().map(|i| file_uri(&i.path)).collect();
            return bus::call_says_yes(call, &uris);
        }
        true
    }

    fn rows(&self, items: &[Item], folder: &Path) -> Vec<Entry> {
        let files: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        self.actions
            .iter()
            .map(|action| match action {
                None => Entry::Separator,
                Some(action) => {
                    let entry = DesktopEntry {
                        id: String::new(),
                        path: self.file.clone(),
                        name: action.name.clone(),
                        exec: action.exec.clone(),
                        icon: action.icon.clone(),
                        terminal: action.terminal,
                        mime_types: Vec::new(),
                        shown: true,
                    };
                    let launches = apps::command_lines(&entry, &files)
                        .into_iter()
                        .map(|line| Launch {
                            line,
                            dir: folder.to_path_buf(),
                            env: Vec::new(),
                            terminal: action.terminal,
                        })
                        .collect();
                    Entry::Action {
                        label: action.name.clone(),
                        access: None,
                        icon: action.icon.clone(),
                        launches,
                    }
                }
            })
            .collect()
    }
}

/// The service menus' rows for `selection`: each menu's actions, those of one `X-KDE-Submenu`
/// together in it, with a line between menus.
fn kde_rows(
    menus: &[ServiceMenu],
    selection: &Selection<'_>,
    types: &dyn Fn(&Item) -> Vec<String>,
    probe: Probe,
) -> Vec<Entry> {
    // A folder's empty space has the menus for the folder, as Dolphin's has.
    let background = [selection.folder_item()];
    let items = if selection.background() {
        &background[..]
    } else {
        selection.items
    };
    let mut out: Vec<Entry> = Vec::new();
    for menu in menus.iter().filter(|m| m.applies(items, types, probe)) {
        let rows = menu.rows(items, selection.folder);
        let Some(label) = &menu.submenu else {
            out.push(Entry::Separator);
            out.extend(rows);
            continue;
        };
        let existing = out.iter_mut().find_map(|e| match e {
            Entry::Submenu { label: l, children } if l == label => Some(children),
            _ => None,
        });
        if let Some(children) = existing {
            children.push(Entry::Separator);
            children.extend(rows);
        } else {
            out.push(Entry::Submenu {
                label: label.clone(),
                children: rows,
            });
        }
    }
    out.into_iter()
        .map(|e| match e {
            Entry::Submenu { label, children } => Entry::Submenu {
                label,
                children: tidy(children),
            },
            other => other,
        })
        .collect()
}

// Nemo's actions.

/// How many items a Nemo action is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Count {
    Single,
    Multiple,
    Any,
    NotNone,
    None,
    Exactly(usize),
}

impl Count {
    fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "s" => Self::Single,
            "m" => Self::Multiple,
            "any" => Self::Any,
            "notnone" => Self::NotNone,
            "none" => Self::None,
            n => Self::Exactly(n.parse().ok()?),
        })
    }

    const fn takes(self, n: usize) -> bool {
        match self {
            Self::Single => n == 1,
            Self::Multiple => n > 1,
            Self::Any => true,
            Self::NotNone => n > 0,
            Self::None => n == 0,
            Self::Exactly(m) => n == m,
        }
    }
}

/// A `.nemo_action` file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NemoAction {
    /// The folder it is in, where a program in `<...>` is.
    dir: PathBuf,
    name: String,
    icon: Option<String>,
    exec: String,
    count: Count,
    extensions: Vec<String>,
    mime_types: Vec<String>,
    separator: Option<String>,
    quote: Option<char>,
    terminal: bool,
    conditions: Vec<String>,
    uri_scheme: Option<String>,
    files: Vec<String>,
    locations: Vec<String>,
}

/// The action in `text`, the file at `path`; `None` when it is off, lacks what it requires, or
/// needs a program that isn't `installed` (or one that is, for `!program`).
fn parse_nemo_action(
    text: &str,
    path: &Path,
    locales: &[String],
    installed: &dyn Fn(&str) -> bool,
) -> Option<NemoAction> {
    let all = groups(text);
    let main = group(&all, "Nemo Action", locales)?;
    if main
        .get("Active")
        .is_some_and(|a| a.eq_ignore_ascii_case("false"))
    {
        return None;
    }
    let present = |dep: &str| {
        if dep.starts_with('/') {
            Path::new(dep).exists()
        } else {
            installed(dep)
        }
    };
    let met = main
        .list("Dependencies")
        .iter()
        .all(|dep| match dep.strip_prefix('!') {
            Some(absent) => !present(absent),
            None => present(dep),
        });
    let extensions = main.list("Extensions");
    let mime_types = main.list("Mimetypes");
    if !met || (extensions.is_empty() && mime_types.is_empty()) {
        return None;
    }
    let quote = main.get("Quote").and_then(|q| match q.as_str() {
        "single" => Some('\''),
        "double" => Some('"'),
        "backtick" => Some('`'),
        _ => None,
    });
    Some(NemoAction {
        dir: path
            .parent()
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf),
        name: main.localized("Name")?,
        icon: main.get("Icon-Name").filter(|i| !i.is_empty()),
        exec: main.get("Exec")?,
        count: Count::parse(&main.get("Selection")?)?,
        extensions,
        mime_types,
        separator: main.get("Separator"),
        quote,
        terminal: main.yes("Terminal"),
        conditions: main.list("Conditions"),
        uri_scheme: main.get("UriScheme").filter(|s| !s.is_empty()),
        files: main.list("Files"),
        locations: main.list("Locations"),
    })
}

/// Whether `path` passes Nemo's `Files`/`Locations` patterns: one allowed (when any is) and no
/// `!` forbidden one matches. An absolute or `~` pattern, or one starting with `*`, is matched
/// against the whole path, any other against the name.
fn passes_patterns(patterns: &[String], path: &Path) -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    let full = path.to_string_lossy();
    let name = path
        .file_name()
        .map_or_else(Default::default, |n| n.to_string_lossy());
    let hit = |pattern: &str| {
        let pattern = match pattern.strip_prefix('~') {
            Some(rest) => format!("{home}{rest}"),
            None => pattern.to_owned(),
        };
        if pattern.starts_with('/') || pattern.starts_with('*') {
            glob_match(&pattern, &full)
        } else {
            glob_match(&pattern, &name)
        }
    };
    let (forbidden, allowed): (Vec<&String>, Vec<&String>) =
        patterns.iter().partition(|p| p.starts_with('!'));
    (allowed.is_empty() || allowed.iter().any(|p| hit(p)))
        && !forbidden.iter().any(|p| hit(&p[1..]))
}

impl NemoAction {
    fn applies(
        &self,
        selection: &Selection<'_>,
        types: &dyn Fn(&Item) -> Vec<String>,
        probe: Probe,
    ) -> bool {
        if !self.count.takes(selection.items.len()) {
            return false;
        }
        if self.uri_scheme.as_deref().is_some_and(|s| s != "file") {
            return false;
        }
        if !self.locations.is_empty() && !passes_patterns(&self.locations, selection.folder) {
            return false;
        }
        let fits = selection.items.iter().all(|item| {
            (self.files.is_empty() || passes_patterns(&self.files, &item.path))
                && (self.extension_fits(item) || self.type_fits(&types(item)))
        });
        fits && self
            .conditions
            .iter()
            .all(|c| self.condition_holds(c, probe))
    }

    fn extension_fits(&self, item: &Item) -> bool {
        let name = item
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().to_lowercase());
        self.extensions.iter().any(|ext| {
            match ext.to_lowercase().as_str() {
                "any" => true,
                "dir" => item.is_dir,
                "nodirs" => !item.is_dir,
                "none" => !item.is_dir && !name.contains('.'),
                // As Nemo compares: the end of the name, a dot or not.
                ext => !item.is_dir && name.ends_with(ext),
            }
        })
    }

    fn type_fits(&self, lineage: &[String]) -> bool {
        self.mime_types
            .iter()
            .any(|pattern| lineage.iter().any(|m| glob_match(pattern, m)))
    }

    /// One of `Conditions`. Arke is never the desktop, can't tell a removable disk or read
    /// GSettings yet: those don't hold, as an unknown one doesn't.
    fn condition_holds(&self, condition: &str, probe: Probe) -> bool {
        let (word, rest) = condition
            .split_once(' ')
            .map_or((condition, ""), |(w, r)| (w, r.trim()));
        match word {
            "dbus" | "exec" if probe == Probe::Assume => true,
            "dbus" => bus::has_owner(rest),
            "exec" => {
                let program = match rest.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
                    Some(own) => self.dir.join(own),
                    None => PathBuf::from(rest),
                };
                exits_zero(&program)
            }
            _ => false,
        }
    }

    fn row(&self, selection: &Selection<'_>) -> Entry {
        let name = self.expand(&self.name, selection, false);
        let (label, access) = mnemonic(&name);
        let launches = self
            .command_line(selection)
            .into_iter()
            .map(|line| Launch {
                line,
                dir: selection.folder.to_path_buf(),
                env: Vec::new(),
                terminal: self.terminal,
            })
            .collect();
        Entry::Action {
            label,
            access,
            icon: self.icon.clone(),
            launches,
        }
    }

    /// `Exec` with its codes filled in and split into words, as Nemo runs it: a program in
    /// `<...>` is in the action's own folder. `None` when its quotes don't close.
    fn command_line(&self, selection: &Selection<'_>) -> Option<Vec<OsString>> {
        let exec = self.exec.trim();
        let (exec, own) = match exec.strip_prefix('<').and_then(|e| e.strip_suffix('>')) {
            Some(inner) => (inner, true),
            None => (exec, false),
        };
        let text = self.expand(exec, selection, true);
        let mut words = shell_words(&text)?;
        if own && let Some(first) = words.first_mut() {
            *first = self.dir.join(&*first).into_os_string();
        }
        Some(words)
    }

    /// `template`'s `%` codes filled in. For a `command` line each path is escaped for where it
    /// goes, so it stays one word whatever it holds, and wrapped in the action's `Quote`; the
    /// paths of a list are apart by its `Separator`, a space by default. For a label, what is
    /// put in keeps its underscores (they would be taken for an access key).
    fn expand(&self, template: &str, selection: &Selection<'_>, command: bool) -> String {
        let display = |p: &Path| {
            p.file_name()
                .map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy())
                .into_owned()
        };
        let first = selection.items.first();
        let mut out = String::new();
        // The quote the text is in so far, for escaping what is put in, and whether a backslash
        // makes the next character plain.
        let mut open: Option<char> = None;
        let mut escaped = false;
        let mut chars = template.chars();
        while let Some(c) = chars.next() {
            if c != '%' || escaped {
                if escaped {
                    escaped = false;
                } else if c == '\\' && open != Some('\'') {
                    escaped = true;
                } else {
                    open = track_quote(open, c);
                }
                out.push(c);
                continue;
            }
            let code = chars.next();
            let values: Vec<String> = match code {
                Some('%') => {
                    out.push('%');
                    continue;
                }
                Some('U') => selection.items.iter().map(|i| file_uri(&i.path)).collect(),
                Some('F') => selection
                    .items
                    .iter()
                    .map(|i| i.path.to_string_lossy().into_owned())
                    .collect(),
                Some('P') => vec![selection.folder.to_string_lossy().into_owned()],
                Some('f' | 'N') => first.map(|i| display(&i.path)).into_iter().collect(),
                Some('p') => vec![display(selection.folder)],
                Some('e') => first
                    .map(|i| {
                        let name = display(&i.path);
                        match name.rfind('.') {
                            Some(dot) if dot > 0 && !i.is_dir => name[..dot].to_owned(),
                            _ => name,
                        }
                    })
                    .into_iter()
                    .collect(),
                // The device (`%D`) and window (`%X`) aren't known here.
                _ => Vec::new(),
            };
            if !command {
                out.push_str(&values.join(" ").replace('_', "__"));
                continue;
            }
            let parts: Vec<String> = values
                .iter()
                .map(|v| match self.quote {
                    Some(q @ ('\'' | '"')) if open.is_none() => {
                        format!("{q}{}{q}", escape_in(v, Some(q)))
                    }
                    // Backticks are no quotes to GLib: they stay in the word, around the path.
                    Some('`') if open.is_none() => format!("\\`{}\\`", escape_in(v, None)),
                    _ => escape_in(v, open),
                })
                .collect();
            out.push_str(&parts.join(self.separator.as_deref().unwrap_or(" ")));
        }
        out
    }
}

/// The quote the text is in after the unescaped `c`, from `open` before it.
fn track_quote(open: Option<char>, c: char) -> Option<char> {
    match (open, c) {
        (None, '\'' | '"') => Some(c),
        (Some(q), c) if q == c => None,
        _ => open,
    }
}

/// `text` written so that, inside the quote `open` (or none), it reads back as itself.
fn escape_in(text: &str, open: Option<char>) -> String {
    match open {
        Some('\'') => text.replace('\'', "'\\''"),
        Some(_) => {
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                if matches!(c, '"' | '\\' | '$' | '`') {
                    out.push('\\');
                }
                out.push(c);
            }
            out
        }
        None => {
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                if !(c.is_alphanumeric() || "-_./,:@%+=~".contains(c)) {
                    out.push('\\');
                }
                out.push(c);
            }
            out
        }
    }
}

/// `text` split into words as a POSIX shell (and GLib's `g_shell_parse_argv`) does, quotes and
/// backslashes undone; `None` when a quote doesn't close.
pub(crate) fn shell_words(text: &str) -> Option<Vec<OsString>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(OsString::from(std::mem::take(&mut word)));
                    in_word = false;
                }
            }
            '#' if !in_word => break,
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        other => word.push(other),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            e @ ('"' | '\\' | '$' | '`') => word.push(e),
                            '\n' => {}
                            other => {
                                word.push('\\');
                                word.push(other);
                            }
                        },
                        other => word.push(other),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some('\n') | None => {}
                    Some(other) => word.push(other),
                }
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        words.push(OsString::from(word));
    }
    Some(words)
}

/// A GTK label's mnemonic: `_` before the access key, `__` for an underscore. The label without
/// them, and the key with where it is.
fn mnemonic(text: &str) -> (String, Option<(char, usize)>) {
    let mut out = String::with_capacity(text.len());
    let mut access = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '_' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('_') => {
                chars.next();
                out.push('_');
            }
            Some(key) if access.is_none() => access = Some((key, out.len())),
            _ => {}
        }
    }
    (out, access)
}

/// Whether `program` runs and exits with 0 within a second (else it is stopped).
fn exits_zero(program: &Path) -> bool {
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new(program)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// The scripts of GNOME Files, Nemo and Caja.

/// An executable file of a scripts folder, or a folder of them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Script {
    File { name: String, path: PathBuf },
    Folder { name: String, children: Vec<Self> },
}

impl Script {
    fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Folder { name, .. } => name,
        }
    }
}

/// The file managers whose scripts run with the selection, as each names its variables
/// (`NAUTILUS_SCRIPT_SELECTED_FILE_PATHS`...). Every script gets all of them, so one copied or
/// linked from another file manager's folder finds its own.
const SCRIPT_VARIABLES: [&str; 3] = ["NAUTILUS", "NEMO", "CAJA"];

/// The folders of scripts, in the order their scripts win a name both have: GNOME Files'
/// (`~/.local/share/nautilus/scripts`), Nemo's (`~/.local/share/nemo/scripts`) and Caja's
/// (`~/.config/caja/scripts`).
fn script_dirs(data_home: Option<&Path>, config_home: Option<&Path>) -> Vec<PathBuf> {
    let data = data_home
        .into_iter()
        .flat_map(|h| [h.join("nautilus/scripts"), h.join("nemo/scripts")]);
    let config = config_home.map(|h| h.join("caja/scripts"));
    data.chain(config).collect()
}

/// The scripts of every folder in `dirs`, as one menu: a folder linked to another is read once,
/// a name two of them have shows once (the first folder's), and subfolders of the same name are
/// merged.
fn read_all_scripts(dirs: &[PathBuf]) -> Vec<Script> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(real) = dir.canonicalize() else {
            continue;
        };
        if seen.contains(&real) {
            continue;
        }
        seen.push(real);
        merge_scripts(&mut out, read_scripts(dir, 0));
    }
    out
}

/// Adds `more` to `into`, by name: a folder both have takes both's scripts, anything else
/// already there stays.
fn merge_scripts(into: &mut Vec<Script>, more: Vec<Script>) {
    for script in more {
        let same = into.iter_mut().find(|s| s.name() == script.name());
        match (same, script) {
            (None, script) => into.push(script),
            (
                Some(Script::Folder { children, .. }),
                Script::Folder {
                    children: theirs, ..
                },
            ) => merge_scripts(children, theirs),
            (Some(_), _) => {}
        }
    }
    sort_scripts(into);
}

/// By name, as the file managers list them.
fn sort_scripts(scripts: &mut [Script]) {
    scripts.sort_by_cached_key(|s| s.name().to_lowercase());
}

/// The scripts in `dir`, by name: executable files, and folders that hold some, not hidden.
fn read_scripts(dir: &Path, depth: usize) -> Vec<Script> {
    // Deep enough for any menu, and an end to a folder linked into itself.
    if depth > 4 {
        return Vec::new();
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Script> = read
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = entry.path();
            if path.is_dir() {
                let children = read_scripts(&path, depth + 1);
                (!children.is_empty()).then_some(Script::Folder { name, children })
            } else {
                is_executable(&path).then_some(Script::File { name, path })
            }
        })
        .collect();
    sort_scripts(&mut out);
    out
}

/// The scripts' rows: each runs with the selected paths as its arguments, in the folder, with
/// the variables GNOME Files, Nemo and Caja set for it ([`SCRIPT_VARIABLES`]).
fn script_rows(scripts: &[Script], selection: &Selection<'_>) -> Vec<Entry> {
    let joined = |each: &dyn Fn(&Item) -> OsString| {
        let mut all = OsString::new();
        for item in selection.items {
            all.push(each(item));
            all.push("\n");
        }
        all
    };
    let paths = joined(&|i| i.path.clone().into_os_string());
    let uris = joined(&|i| file_uri(&i.path).into());
    let current: OsString = file_uri(selection.folder).into();
    let env: Vec<(String, OsString)> = SCRIPT_VARIABLES
        .iter()
        .flat_map(|kind| {
            [
                (format!("{kind}_SCRIPT_SELECTED_FILE_PATHS"), paths.clone()),
                (format!("{kind}_SCRIPT_SELECTED_URIS"), uris.clone()),
                (format!("{kind}_SCRIPT_CURRENT_URI"), current.clone()),
            ]
        })
        .collect();
    scripts
        .iter()
        .map(|script| match script {
            Script::Folder { name, children } => Entry::Submenu {
                label: name.clone(),
                children: script_rows(children, selection),
            },
            Script::File { name, path } => {
                let mut line = vec![path.clone().into_os_string()];
                line.extend(
                    selection
                        .items
                        .iter()
                        .map(|i| i.path.clone().into_os_string()),
                );
                Entry::Action {
                    label: name.clone(),
                    access: None,
                    icon: None,
                    launches: vec![Launch {
                        line,
                        dir: selection.folder.to_path_buf(),
                        env: env.clone(),
                        terminal: false,
                    }],
                }
            }
        })
        .collect()
}

/// The session bus, for the conditions that ask it.
mod bus {
    use std::time::Duration;

    use zbus::blocking::Connection;

    /// A connection that gives up on a call after a moment: a menu is waiting.
    fn connect() -> Option<Connection> {
        zbus::blocking::connection::Builder::session()
            .ok()?
            .method_timeout(Duration::from_millis(500))
            .build()
            .ok()
    }

    /// Whether some program owns the bus name `name`.
    pub(super) fn has_owner(name: &str) -> bool {
        let Some(bus) = connect() else {
            return false;
        };
        bus.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(name,),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<bool>().ok())
        .unwrap_or(false)
    }

    /// KDE's `X-KDE-ShowIfDBusCall`, `service path interface method` (or `... interface.method`):
    /// called with the items' URIs, whether it answers true.
    pub(super) fn call_says_yes(spec: &str, uris: &[String]) -> bool {
        let words: Vec<&str> = spec.split_whitespace().collect();
        let (service, path, interface, method) = match words.as_slice() {
            [s, p, i, m] => (*s, *p, *i, *m),
            [s, p, im] => match im.rsplit_once('.') {
                Some((i, m)) => (*s, *p, i, m),
                None => return false,
            },
            _ => return false,
        };
        let Some(bus) = connect() else {
            return false;
        };
        bus.call_method(Some(service), path, Some(interface), method, &(uris,))
            .ok()
            .and_then(|reply| reply.body().deserialize::<bool>().ok())
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[String] = &[];

    fn item(path: &str, is_dir: bool) -> Item {
        Item {
            path: path.into(),
            is_dir,
        }
    }

    /// Types by extension, as a tiny database would give them.
    #[expect(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "the name is lowercased first"
    )]
    fn types(item: &Item) -> Vec<String> {
        if item.is_dir {
            return vec!["inode/directory".into()];
        }
        let name = item.path.to_string_lossy().to_lowercase();
        let mut out: Vec<String> = if name.ends_with(".png") {
            vec!["image/png".into()]
        } else if name.ends_with(".txt") {
            vec!["text/plain".into()]
        } else if name.ends_with(".tar.gz") {
            vec![
                "application/x-compressed-tar".into(),
                "application/gzip".into(),
            ]
        } else {
            Vec::new()
        };
        out.push("application/octet-stream".into());
        out
    }

    fn all(_: &str) -> bool {
        true
    }

    fn launches(entry: &Entry) -> Vec<Vec<String>> {
        match entry {
            Entry::Action { launches, .. } => launches
                .iter()
                .map(|l| {
                    l.line
                        .iter()
                        .map(|w| w.to_string_lossy().into_owned())
                        .collect()
                })
                .collect(),
            _ => panic!("not an action: {entry:?}"),
        }
    }

    fn label(entry: &Entry) -> &str {
        match entry {
            Entry::Action { label, .. } | Entry::Submenu { label, .. } => label,
            Entry::Separator => "---",
        }
    }

    const KONSOLE: &str = "\
[Desktop Entry]
Type=Service
X-KDE-ServiceTypes=KonqPopupMenu/Plugin
MimeType=inode/directory;
Actions=openHere;_SEPARATOR_;split;
X-KDE-Submenu=Konsole
X-KDE-Submenu[zh_TW]=終端機

[Desktop Action openHere]
Name=Open Terminal Here
Name[zh_TW]=在此開啟終端機
Icon=utilities-terminal
Exec=konsole --workdir %f

[Desktop Action split]
TryExec=missing-program
Name=Split
Exec=konsole --split %f
";

    fn installed(program: &str) -> bool {
        program != "missing-program"
    }

    #[test]
    fn service_menus_read_as_dolphin_reads_them() {
        let locales = vec!["zh_TW".to_owned(), "zh".to_owned()];
        let path = Path::new("/usr/share/kio/servicemenus/konsole.desktop");
        let menu = parse_service_menu(KONSOLE, path, &locales, &installed).expect("a menu");
        assert_eq!(menu.mime_types, ["inode/directory"]);
        assert_eq!(menu.submenu.as_deref(), Some("終端機"));
        // The action whose program is missing is left out; the separator stays.
        assert_eq!(menu.actions.len(), 2);
        assert!(menu.actions[1].is_none());
        let open = menu.actions[0].as_ref().expect("open");
        assert_eq!(open.name, "在此開啟終端機");
        assert_eq!(open.icon.as_deref(), Some("utilities-terminal"));

        let hidden = KONSOLE.replace("Type=Service", "Type=Service\nHidden=true");
        assert!(parse_service_menu(&hidden, path, NONE, &installed).is_none());
        let app = KONSOLE.replace("Type=Service", "Type=Application");
        assert!(parse_service_menu(&app, path, NONE, &installed).is_none());
    }

    #[test]
    fn service_menus_match_types_counts_and_protocols() {
        let path = Path::new("/k.desktop");
        let menu = |extra: &str| {
            let text = format!(
                "[Desktop Entry]\nType=Service\n{extra}\nActions=a;\n\n\
                 [Desktop Action a]\nName=A\nExec=a %F\n"
            );
            parse_service_menu(&text, path, NONE, &all).expect("a menu")
        };
        let png = [item("/p/a.png", false)];
        let two = [item("/p/a.png", false), item("/p/b.txt", false)];
        let dir = [item("/p/d", true)];
        let fits = |m: &ServiceMenu, items: &[Item]| m.applies(items, &types, Probe::Ask);

        let images = menu("MimeType=image/*;");
        assert!(fits(&images, &png));
        assert!(!fits(&images, &two), "every item must match");
        assert!(!fits(&images, &dir));

        let files = menu("MimeType=all/allfiles;");
        assert!(fits(&files, &two));
        assert!(!fits(&files, &dir));
        assert!(fits(&menu("MimeType=all/all;"), &dir));
        // A type's parents count: a .tar.gz is gzip.
        let gz = menu("MimeType=application/gzip;");
        assert!(fits(&gz, &[item("/p/a.tar.gz", false)]));
        // Every file is a stream of bytes; a folder isn't.
        let bytes = menu("MimeType=application/octet-stream;");
        assert!(fits(&bytes, &two));
        assert!(!fits(&bytes, &dir));

        let not_text = menu("MimeType=all/allfiles;\nX-KDE-ExcludeMimeTypes=text/plain;");
        assert!(fits(&not_text, &png));
        assert!(!fits(&not_text, &two));

        let pair = menu("MimeType=all/allfiles;\nX-KDE-RequiredNumberOfUrls=2;");
        assert!(fits(&pair, &two));
        assert!(!fits(&pair, &png));
        let one = menu("MimeType=all/allfiles;\nX-KDE-MaxNumberOfUrls=1;");
        assert!(fits(&one, &png));
        assert!(!fits(&one, &two));
        let remote = menu("MimeType=all/all;\nX-KDE-Protocols=smb,sftp;");
        assert!(!fits(&remote, &png));
        let local = menu("MimeType=all/all;\nX-KDE-Protocols=file;");
        assert!(fits(&local, &png));
    }

    #[test]
    fn service_menus_group_into_their_submenus_and_run_with_the_items() {
        let path = Path::new("/usr/share/kio/servicemenus/konsole.desktop");
        let menu = parse_service_menu(KONSOLE, path, NONE, &all).expect("a menu");
        let catalog = Catalog {
            kde: vec![menu.clone(), menu],
            ..Catalog::default()
        };
        // The folder's empty space: the menus for the folder itself.
        let folder = Path::new("/home/me/a b");
        let selection = Selection { items: &[], folder };
        let rows = catalog.menu(&selection, &types, Probe::Ask, "Scripts");
        assert_eq!(rows.len(), 1, "{rows:?}");
        let Entry::Submenu { label, children } = &rows[0] else {
            panic!("a submenu: {rows:?}");
        };
        assert_eq!(label, "Konsole");
        // The two files' actions, together in one submenu, apart by lines.
        let labels: Vec<&str> = children.iter().map(super::tests::label).collect();
        assert_eq!(
            labels,
            [
                "Open Terminal Here",
                "---",
                "Split",
                "---",
                "Open Terminal Here",
                "---",
                "Split"
            ]
        );
        assert_eq!(
            launches(&children[0]),
            [["konsole", "--workdir", "/home/me/a b"]]
        );
        // Files: none of them is a folder.
        let png = [item("/p/a.png", false)];
        let selection = Selection {
            items: &png,
            folder: Path::new("/p"),
        };
        assert!(
            catalog
                .menu(&selection, &types, Probe::Ask, "Scripts")
                .is_empty()
        );
    }

    const MOUNT: &str = "\
[Nemo Action]
Name=_Mount archive
Comment=Mount %f to browse its contents
Exec=gnome-disk-image-mounter %U
Selection=s
Mimetypes=application/gzip;application/zip;
Icon-Name=mount-archive-symbolic
Dependencies=gnome-disk-image-mounter;
";

    fn nemo(text: &str) -> NemoAction {
        parse_nemo_action(
            text,
            Path::new("/usr/share/nemo/actions/x.nemo_action"),
            NONE,
            &all,
        )
        .expect("an action")
    }

    #[test]
    fn nemo_actions_read_as_nemo_reads_them() {
        let path = Path::new("/usr/share/nemo/actions/mount.nemo_action");
        let action = parse_nemo_action(MOUNT, path, NONE, &all).expect("an action");
        assert_eq!(action.count, Count::Single);
        assert_eq!(action.dir, Path::new("/usr/share/nemo/actions"));
        let off = format!("{MOUNT}Active=false\n");
        assert!(parse_nemo_action(&off, path, NONE, &all).is_none());
        let missing = |p: &str| p != "gnome-disk-image-mounter";
        assert!(parse_nemo_action(MOUNT, path, NONE, &missing).is_none());
        let reversed = MOUNT.replace("Dependencies=", "Dependencies=!");
        assert!(parse_nemo_action(&reversed, path, NONE, &all).is_none());
        assert!(parse_nemo_action(&reversed, path, NONE, &missing).is_some());
        // Neither extensions nor types: Nemo doesn't load it.
        let bare = MOUNT.replace("Mimetypes=application/gzip;application/zip;\n", "");
        assert!(parse_nemo_action(&bare, path, NONE, &all).is_none());
    }

    #[test]
    fn nemo_actions_match_counts_extensions_and_types() {
        let fits = |a: &NemoAction, items: &[Item]| {
            let selection = Selection {
                items,
                folder: Path::new("/p"),
            };
            a.applies(&selection, &types, Probe::Ask)
        };
        let gz = [item("/p/a.tar.gz", false)];
        let png = [item("/p/a.png", false)];
        let two = [item("/p/a.png", false), item("/p/b.PNG", false)];
        let mount = nemo(MOUNT);
        assert!(fits(&mount, &gz), "a parent type counts");
        assert!(!fits(&mount, &png));
        assert!(!fits(&mount, &[]));

        let pictures =
            nemo("[Nemo Action]\nName=P\nExec=p %F\nSelection=notnone\nExtensions=png;\n");
        assert!(fits(&pictures, &two), "extensions compare without case");
        assert!(!fits(&pictures, &[]));
        let dirs = nemo("[Nemo Action]\nName=D\nExec=d\nSelection=any\nExtensions=dir;\n");
        assert!(fits(&dirs, &[item("/p/d", true)]));
        assert!(!fits(&dirs, &png));
        assert!(fits(&dirs, &[]), "any takes the empty space too");
        let background =
            nemo("[Nemo Action]\nName=B\nExec=b %P\nSelection=None\nExtensions=any;\n");
        assert!(fits(&background, &[]));
        assert!(!fits(&background, &png));
        let images = nemo("[Nemo Action]\nName=I\nExec=i\nSelection=m\nMimetypes=image/*;\n");
        assert!(fits(&images, &two));
        assert!(!fits(&images, &png), "m is more than one");

        // Conditions: the desktop, never; an unknown one, never.
        let desktop = nemo(
            "[Nemo Action]\nName=W\nExec=w\nSelection=none\nExtensions=any;\nConditions=desktop;\n",
        );
        assert!(!fits(&desktop, &[]));
        let assumed = nemo(
            "[Nemo Action]\nName=W\nExec=w\nSelection=none\nExtensions=any;\nConditions=dbus org.Nothing.Here;\n",
        );
        let selection = Selection {
            items: &[],
            folder: Path::new("/p"),
        };
        assert!(assumed.applies(&selection, &types, Probe::Assume));

        let dotfiles = nemo(
            "[Nemo Action]\nName=F\nExec=f\nSelection=s\nExtensions=any;\nFiles=.*;!.config;\n",
        );
        assert!(fits(&dotfiles, &[item("/h/.bashrc", false)]));
        assert!(!fits(&dotfiles, &[item("/h/.config", true)]));
        assert!(!fits(&dotfiles, &png));
    }

    #[test]
    fn nemo_commands_keep_each_path_one_word() {
        let items = [item("/p/a b.png", false), item("/p/it's.png", false)];
        let selection = Selection {
            items: &items,
            folder: Path::new("/p/my \"folder\""),
        };
        let line = |exec: &str| -> Vec<String> {
            let action = nemo(&format!(
                "[Nemo Action]\nName=X\nExec={exec}\nSelection=any\nExtensions=any;\n"
            ));
            action
                .command_line(&selection)
                .expect("a line")
                .iter()
                .map(|w| w.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(line("tool %F"), ["tool", "/p/a b.png", "/p/it's.png"]);
        assert_eq!(line("tool -d\"%P\""), ["tool", "-d/p/my \"folder\""]);
        assert_eq!(line("tool '%P'"), ["tool", "/p/my \"folder\""]);
        assert_eq!(
            line("gsettings set k \"%U\""),
            [
                "gsettings",
                "set",
                "k",
                "file:///p/a%20b.png file:///p/it's.png"
            ]
        );
        assert_eq!(line("echo %f %% %e"), ["echo", "a b.png", "%", "a b"]);
        assert_eq!(
            line("sh -c 'dbus-send --print-reply >/dev/null'"),
            ["sh", "-c", "dbus-send --print-reply >/dev/null"]
        );
        let own =
            nemo("[Nemo Action]\nName=X\nExec=<run.py -r %P>\nSelection=any\nExtensions=any;\n");
        let words = own.command_line(&selection).expect("a line");
        assert_eq!(words[0], "/usr/share/nemo/actions/run.py");
        assert_eq!(words[2], "/p/my \"folder\"");

        let joined = nemo(
            "[Nemo Action]\nName=X\nExec=tool %F\nSelection=any\nExtensions=any;\nSeparator=,\nQuote=double\n",
        );
        let words = joined.command_line(&selection).expect("a line");
        assert_eq!(words, ["tool", "/p/a b.png,/p/it's.png"]);
    }

    #[test]
    fn nemo_names_fill_codes_and_take_their_access_key() {
        let items = [item("/p/photo.png", false)];
        let selection = Selection {
            items: &items,
            folder: Path::new("/p"),
        };
        let action = nemo(
            "[Nemo Action]\nName=Create a new l_auncher for %N\nExec=x\nSelection=s\nExtensions=any;\n",
        );
        let Entry::Action { label, access, .. } = action.row(&selection) else {
            panic!("an action");
        };
        assert_eq!(label, "Create a new launcher for photo.png");
        assert_eq!(access, Some(('a', "Create a new l".len())));
        assert_eq!(mnemonic("a__b"), ("a_b".to_owned(), None));
    }

    #[test]
    fn shell_words_undo_quotes_as_glib_does() {
        let words = |t: &str| -> Vec<String> {
            shell_words(t)
                .expect("closed")
                .iter()
                .map(|w| w.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            words(r#"a "b c" 'd "e"' f\ g"#),
            ["a", "b c", "d \"e\"", "f g"]
        );
        assert_eq!(words(r#""a\"b\x""#), ["a\"b\\x"]);
        assert_eq!(words("a # comment"), ["a"]);
        assert_eq!(words("a#b"), ["a#b"]);
        assert_eq!(words("''"), [""]);
        assert!(shell_words("'open").is_none());
    }

    #[test]
    fn scripts_run_with_the_items_and_gnome_files_variables() {
        let catalog = Catalog {
            scripts: vec![
                Script::File {
                    name: "resize".into(),
                    path: "/s/resize".into(),
                },
                Script::Folder {
                    name: "git".into(),
                    children: vec![Script::File {
                        name: "status".into(),
                        path: "/s/git/status".into(),
                    }],
                },
            ],
            ..Catalog::default()
        };
        let items = [item("/p/a b.png", false)];
        let selection = Selection {
            items: &items,
            folder: Path::new("/p"),
        };
        let rows = catalog.menu(&selection, &types, Probe::Ask, "Scripts");
        let [Entry::Submenu { label, children }] = rows.as_slice() else {
            panic!("one submenu: {rows:?}");
        };
        assert_eq!(label, "Scripts");
        assert_eq!(launches(&children[0]), [["/s/resize", "/p/a b.png"]]);
        let Entry::Action { launches: l, .. } = &children[0] else {
            panic!("an action");
        };
        let var = |name: &str| {
            l[0].env
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };
        assert_eq!(
            var("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS").as_deref(),
            Some("/p/a b.png\n")
        );
        assert_eq!(
            var("NAUTILUS_SCRIPT_SELECTED_URIS").as_deref(),
            Some("file:///p/a%20b.png\n")
        );
        assert_eq!(
            var("NAUTILUS_SCRIPT_CURRENT_URI").as_deref(),
            Some("file:///p")
        );
        // A script made for Nemo or Caja finds its own.
        for kind in ["NEMO", "CAJA"] {
            assert_eq!(
                var(&format!("{kind}_SCRIPT_SELECTED_FILE_PATHS")).as_deref(),
                Some("/p/a b.png\n")
            );
            assert_eq!(
                var(&format!("{kind}_SCRIPT_SELECTED_URIS")).as_deref(),
                Some("file:///p/a%20b.png\n")
            );
            assert_eq!(
                var(&format!("{kind}_SCRIPT_CURRENT_URI")).as_deref(),
                Some("file:///p")
            );
        }
        assert_eq!(super::tests::label(&children[1]), "git");
    }

    #[test]
    fn scripts_of_gnome_files_nemo_and_caja_show_once() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("share");
        let config = tmp.path().join("config");
        let script = |path: &Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let nautilus = data.join("nautilus/scripts");
        script(&nautilus.join("Resize"));
        script(&nautilus.join("tools/Zip"));
        // Caja's: one of the same name, its own, and more in a folder GNOME Files has too.
        let caja = config.join("caja/scripts");
        script(&caja.join("Resize"));
        script(&caja.join("Mail"));
        script(&caja.join("tools/Hash"));
        // Nemo's is a link to GNOME Files' folder, as people share one: read once.
        std::fs::create_dir_all(data.join("nemo")).unwrap();
        std::os::unix::fs::symlink(&nautilus, data.join("nemo/scripts")).unwrap();

        let dirs = script_dirs(Some(&data), Some(&config));
        assert_eq!(
            dirs,
            [
                data.join("nautilus/scripts"),
                data.join("nemo/scripts"),
                config.join("caja/scripts")
            ]
        );
        let scripts = read_all_scripts(&dirs);
        assert_eq!(
            scripts,
            [
                Script::File {
                    name: "Mail".into(),
                    path: caja.join("Mail")
                },
                Script::File {
                    name: "Resize".into(),
                    path: nautilus.join("Resize")
                },
                Script::Folder {
                    name: "tools".into(),
                    children: vec![
                        Script::File {
                            name: "Hash".into(),
                            path: caja.join("tools/Hash")
                        },
                        Script::File {
                            name: "Zip".into(),
                            path: nautilus.join("tools/Zip")
                        },
                    ],
                },
            ]
        );
        assert!(read_all_scripts(&[tmp.path().join("missing")]).is_empty());
    }

    #[test]
    fn rows_of_kinds_are_apart_and_nothing_gives_nothing() {
        let catalog = Catalog {
            nemo: vec![nemo(
                "[Nemo Action]\nName=N\nExec=n\nSelection=any\nExtensions=any;\n",
            )],
            scripts: vec![Script::File {
                name: "s".into(),
                path: "/s".into(),
            }],
            ..Catalog::default()
        };
        let selection = Selection {
            items: &[],
            folder: Path::new("/p"),
        };
        let rows = catalog.menu(&selection, &types, Probe::Ask, "Scripts");
        let labels: Vec<&str> = rows.iter().map(label).collect();
        assert_eq!(labels, ["N", "---", "Scripts"]);
        assert!(
            Catalog::default()
                .menu(&selection, &types, Probe::Ask, "Scripts")
                .is_empty()
        );
        assert!(Catalog::default().is_empty());
    }
}
