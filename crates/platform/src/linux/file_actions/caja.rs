// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Caja's actions, for "More options": the `.desktop` files of FileManager-Actions
//! (`caja-actions`), read from `file-manager/actions` in the user's data folder and in each of
//! `$XDG_DATA_DIRS` (the folders caja-actions' own desktop provider scans, not their subfolders),
//! matched to the items as its `na_icontext_is_candidate` matches them and started as its
//! `na_tokens_execute_action` starts them.
//!
//! Nemo's `.nemo_action` files are another format and Nemo reads no `file-manager/actions`:
//! nothing of Nemo's support covers these.

use std::collections::HashSet;
use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::{
    Entry, Item, Launch, Probe, Selection, files_in, group, groups, is_executable, mnemonic,
    shell_words,
};
use crate::linux::file_manager::file_uri;
use crate::linux::mime::glob_match;

/// What a node of the menu tree may be shown for: caja-actions' `NAIContext`, of an action, a
/// menu or one profile of an action.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Context {
    only_in: Vec<String>,
    not_in: Vec<String>,
    /// `ShowIfRegistered`: caja-actions never shows what has it.
    never: bool,
    show_if_true: Option<String>,
    show_if_running: Option<String>,
    mime_types: Vec<String>,
    basenames: Vec<String>,
    match_case: bool,
    /// `SelectionCount` (`>0`): the comparison and the number; `None` for no check.
    count: Option<(char, i64)>,
    schemes: Vec<String>,
    folders: Vec<String>,
    capabilities: Vec<String>,
}

/// Where a profile or action runs: normal, or in a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Profile {
    ctx: Context,
    /// The program and its parameters.
    exec: String,
    /// The folder it starts in (`%d`).
    dir: String,
    terminal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Body {
    Action {
        /// For a selection's menu (`TargetContext`).
        selection: bool,
        /// For a folder's empty space (`TargetLocation`).
        location: bool,
        profiles: Vec<Profile>,
    },
    /// The ids of the nodes in it, in order.
    Menu(Vec<String>),
}

/// One file: an action or a menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Node {
    /// The file's name without `.desktop`.
    id: String,
    label: String,
    icon: Option<String>,
    ctx: Context,
    body: Body,
}

/// The nodes of every file in the folders caja-actions reads.
pub(super) fn read(locales: &[String], installed: &dyn Fn(&str) -> bool) -> Vec<Node> {
    let dirs = crate::linux::xdg::data_dirs()
        .into_iter()
        .map(|d| d.join("file-manager/actions"));
    files_in(dirs, "desktop")
        .into_iter()
        .filter_map(|(path, text)| {
            let id = path.file_stem()?.to_string_lossy().into_owned();
            parse(&text, &id, locales, installed)
        })
        .collect()
}

fn context(g: &super::Group<'_>, installed: &dyn Fn(&str) -> bool) -> Option<Context> {
    if let Some(program) = g.get("TryExec").filter(|p| !p.is_empty()) {
        let found = if program.starts_with('/') {
            is_executable(Path::new(&program))
        } else {
            installed(&program)
        };
        if !found {
            return None;
        }
    }
    let count = match g.get("SelectionCount") {
        None => Some(('>', 0)),
        Some(s) if s.trim().is_empty() => None,
        Some(s) => {
            let s = s.trim();
            let sign = s.chars().next()?;
            Some((sign, atoi(&s[sign.len_utf8()..])))
        }
    };
    Some(Context {
        only_in: g.list("OnlyShowIn"),
        not_in: g.list("NotShowIn"),
        never: g.get("ShowIfRegistered").is_some_and(|v| !v.is_empty()),
        show_if_true: g.get("ShowIfTrue").filter(|v| !v.is_empty()),
        show_if_running: g.get("ShowIfRunning").filter(|v| !v.is_empty()),
        mime_types: g.list("MimeTypes"),
        basenames: g.list("Basenames"),
        match_case: g.get("Matchcase").is_none_or(|v| v == "true"),
        count,
        schemes: g.list("Schemes"),
        folders: g.list("Folders"),
        capabilities: g.list("Capabilities"),
    })
}

/// The node in the file `text`, named `id`; `None` when it is off (`Enabled=false`), needs a
/// program that isn't `installed`, or is no action that can run.
pub(super) fn parse(
    text: &str,
    id: &str,
    locales: &[String],
    installed: &dyn Fn(&str) -> bool,
) -> Option<Node> {
    let all = groups(text);
    let main = group(&all, "Desktop Entry", locales)?;
    if main.get("Enabled").is_some_and(|e| e == "false") {
        return None;
    }
    let ctx = context(&main, installed)?;
    // The files CACT writes have `Name[C]` and a few more, no `Name` without a language.
    let text = |key: &str| {
        main.localized(key)
            .or_else(|| main.get(&format!("{key}[C]")))
            .or_else(|| main.get(&format!("{key}[en]")))
    };
    let label = text("Name")?;
    let icon = text("Icon").filter(|i| !i.is_empty());
    let body = match main.get("Type")?.as_str() {
        "Menu" => Body::Menu(main.list("ItemsList")),
        "Action" => {
            let ids = main.list("Profiles");
            let profiles = if ids.is_empty() {
                // Files before profiles existed hold the command in the main group.
                profile(&main, installed).into_iter().collect()
            } else {
                ids.iter()
                    .filter_map(|p| {
                        let g = group(&all, &format!("X-Action-Profile {p}"), locales)?;
                        profile(&g, installed)
                    })
                    .collect::<Vec<_>>()
            };
            if profiles.is_empty() {
                return None;
            }
            Body::Action {
                selection: main.get("TargetContext").is_none_or(|v| v == "true"),
                location: main.get("TargetLocation").is_some_and(|v| v == "true"),
                profiles,
            }
        }
        _ => return None,
    };
    Some(Node {
        id: id.to_owned(),
        label,
        icon,
        ctx,
        body,
    })
}

/// A profile, `None` when it has no command, runs minimized or maximized (caja-actions starts
/// nothing then) or needs a program that isn't installed.
fn profile(g: &super::Group<'_>, installed: &dyn Fn(&str) -> bool) -> Option<Profile> {
    let exec = g.get("Exec").filter(|e| !e.trim().is_empty())?;
    let terminal = match g.get("ExecutionMode").as_deref().unwrap_or("Normal") {
        "Normal" => false,
        "Terminal" | "Embedded" | "DisplayOutput" => true,
        _ => return None,
    };
    Some(Profile {
        ctx: context(g, installed)?,
        exec,
        dir: g
            .get("Path")
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "%d".to_owned()),
        terminal,
    })
}

/// The number a text starts with, as C's `atoi` reads it; 0 for none.
fn atoi(text: &str) -> i64 {
    let text = text.trim_start();
    let end = text
        .char_indices()
        .take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && "+-".contains(*c)))
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    text[..end].parse().unwrap_or(0)
}

/// An assertion and whether it holds (`!` before one negates it).
fn assertion(pattern: &str) -> (bool, &str) {
    let pattern = pattern.trim();
    match pattern.strip_prefix('!') {
        Some(rest) => (false, rest),
        None => (true, pattern),
    }
}

/// The items a menu is being made for, with what is asked of them at once.
struct Subject<'a> {
    items: &'a [Item],
    /// Each item's type, then what it is a kind of.
    lineages: Vec<Vec<String>>,
    probe: Probe,
}

impl Subject<'_> {
    fn mime_of(&self, i: usize) -> &str {
        self.lineages[i].first().map_or("", String::as_str)
    }
}

/// Whether `pattern` is a type everything is (`*/*`, `all`, ...).
fn any_type(pattern: &str) -> bool {
    matches!(pattern, "*" | "*/*" | "*/all" | "all" | "all/*" | "all/all")
}

/// Whether an item of type `lineage` is of the type `pattern`.
fn is_type_of(pattern: &str, lineage: &[String], is_dir: bool) -> bool {
    if any_type(pattern) {
        return true;
    }
    if matches!(
        pattern,
        "allfiles" | "*/allfiles" | "allfiles/*" | "allfiles/all" | "all/allfiles"
    ) && !is_dir
    {
        return true;
    }
    lineage.iter().any(|m| glob_match(pattern, m))
}

impl Context {
    fn holds(&self, subject: &Subject<'_>) -> bool {
        !self.never
            && self.shown_in_desktop()
            && self.types_fit(subject)
            && self.names_fit(subject)
            && self.count_fits(subject.items.len())
            && self.schemes_fit()
            && self.folders_fit(subject)
            && self.capabilities_fit(subject)
            && self.commands_fit(subject.probe)
    }

    fn shown_in_desktop(&self) -> bool {
        let now = crate::linux::xdg::current_desktops();
        let listed = |list: &[String]| list.iter().any(|d| now.contains(&d.to_ascii_lowercase()));
        if self.only_in.is_empty() {
            self.not_in.is_empty() || !listed(&self.not_in)
        } else {
            listed(&self.only_in)
        }
    }

    /// Each item must be of one of the types allowed and none of those forbidden; a list of
    /// nothing but wildcards (or none) takes all.
    fn types_fit(&self, subject: &Subject<'_>) -> bool {
        if self.mime_types.iter().all(|m| any_type(assertion(m).1)) {
            return true;
        }
        subject.items.iter().enumerate().all(|(i, item)| {
            if subject.mime_of(i).is_empty() {
                return false;
            }
            let mut matched = false;
            for pattern in &self.mime_types {
                let (positive, pattern) = assertion(pattern);
                if (!positive || !matched) && is_type_of(pattern, &subject.lineages[i], item.is_dir)
                {
                    if !positive {
                        return false;
                    }
                    matched = true;
                }
            }
            matched
        })
    }

    fn names_fit(&self, subject: &Subject<'_>) -> bool {
        if self.basenames.is_empty() || self.basenames == ["*"] {
            return true;
        }
        let fold = |text: &str| {
            if self.match_case {
                text.to_owned()
            } else {
                text.to_lowercase()
            }
        };
        subject.items.iter().all(|item| {
            let name = fold(
                &item
                    .path
                    .file_name()
                    .map_or_else(Default::default, |n| n.to_string_lossy().into_owned()),
            );
            let mut matched = false;
            for pattern in &self.basenames {
                let folded = fold(pattern);
                let (positive, pattern) = assertion(&folded);
                if (!positive || !matched) && glob_match(pattern, &name) {
                    if !positive {
                        return false;
                    }
                    matched = true;
                }
            }
            matched
        })
    }

    fn count_fits(&self, n: usize) -> bool {
        let Some((sign, limit)) = self.count else {
            return true;
        };
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        match sign {
            '<' => n < limit,
            '=' => n == limit,
            '>' => n > limit,
            _ => false,
        }
    }

    /// Every item is a local file.
    fn schemes_fit(&self) -> bool {
        if self.schemes.is_empty() || self.schemes == ["*"] {
            return true;
        }
        let mut matched = false;
        for pattern in &self.schemes {
            let (positive, pattern) = assertion(pattern);
            if (!positive || !matched) && (pattern == "*" || pattern == "file") {
                if !positive {
                    return false;
                }
                matched = true;
            }
        }
        matched
    }

    /// The folders the items are in must be under those allowed and not under those forbidden.
    fn folders_fit(&self, subject: &Subject<'_>) -> bool {
        if self.folders.is_empty() || self.folders == ["/"] {
            return true;
        }
        let mut seen: HashSet<PathBuf> = HashSet::new();
        subject.items.iter().all(|item| {
            let dir = item
                .path
                .parent()
                .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
            if !seen.insert(dir.clone()) {
                return true;
            }
            let dir = dir.to_string_lossy();
            self.folders.iter().all(|pattern| {
                let (positive, pattern) = assertion(pattern);
                let under = (pattern.contains('*') && glob_match(pattern, &dir))
                    || dir.starts_with(pattern);
                under == positive
            })
        })
    }

    fn capabilities_fit(&self, subject: &Subject<'_>) -> bool {
        subject.items.iter().all(|item| {
            self.capabilities.iter().all(|cap| {
                let (positive, cap) = assertion(cap);
                let has = match cap {
                    "Owner" => std::fs::metadata(&item.path)
                        // SAFETY: `geteuid` takes nothing and cannot fail.
                        .is_ok_and(|m| m.uid() == unsafe { libc::geteuid() }),
                    "Readable" => can(&item.path, libc::R_OK),
                    "Writable" => can(&item.path, libc::W_OK),
                    "Executable" => can(&item.path, libc::X_OK),
                    "Local" => true,
                    _ => false,
                };
                has == positive
            })
        })
    }

    /// `ShowIfTrue` and `ShowIfRunning`, which ask the running system.
    fn commands_fit(&self, probe: Probe) -> bool {
        if probe == Probe::Assume {
            return true;
        }
        if let Some(command) = &self.show_if_true {
            let says_true = shell_words(command)
                .is_some_and(|words| stdout_of(&words).is_some_and(|out| out == "true"));
            if !says_true {
                return false;
            }
        }
        self.show_if_running.as_deref().is_none_or(is_running)
    }
}

/// Whether the current user may `mode` (`R_OK`, ...) the file at `path`.
fn can(path: &Path, mode: libc::c_int) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that lives through the call.
    unsafe { libc::access(path.as_ptr(), mode) == 0 }
}

/// What a program writes to its standard output, run without a shell; `None` when it won't
/// start or doesn't end within a second.
fn stdout_of(words: &[OsString]) -> Option<String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let (program, args) = words.split_first()?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Whether a program named as `program`'s last part is running (a process's name in
/// `/proc/<pid>/comm` is cut at 15 bytes).
fn is_running(program: &str) -> bool {
    let name = program.rsplit('/').next().unwrap_or(program);
    let name = &name.as_bytes()[..name.len().min(15)];
    std::fs::read_dir("/proc").is_ok_and(|procs| {
        procs.flatten().any(|p| {
            std::fs::read(p.path().join("comm"))
                .is_ok_and(|comm| comm.strip_suffix(b"\n").unwrap_or(&comm) == name)
        })
    })
}

/// The rows for `selection`: the top nodes (those no menu holds) ordered by label, menus with
/// what is in them.
pub(super) fn rows(
    nodes: &[Node],
    selection: &Selection<'_>,
    types: &dyn Fn(&Item) -> Vec<String>,
    probe: Probe,
) -> Vec<Entry> {
    // A folder's empty space has the actions for the folder, as Caja's has.
    let background = [selection.folder_item()];
    let items = if selection.background() {
        &background[..]
    } else {
        selection.items
    };
    let subject = Subject {
        items,
        lineages: items.iter().map(types).collect(),
        probe,
    };
    let held: HashSet<&str> = nodes
        .iter()
        .filter_map(|n| match &n.body {
            Body::Menu(ids) => Some(ids.iter().map(String::as_str)),
            Body::Action { .. } => None,
        })
        .flatten()
        .collect();
    let mut top: Vec<&Node> = nodes
        .iter()
        .filter(|n| !held.contains(n.id.as_str()))
        .collect();
    top.sort_by_cached_key(|n| n.label.to_lowercase());
    top.into_iter()
        .filter_map(|n| row(n, nodes, selection, &subject, 0))
        .collect()
}

fn row(
    node: &Node,
    nodes: &[Node],
    selection: &Selection<'_>,
    subject: &Subject<'_>,
    depth: usize,
) -> Option<Entry> {
    // Deep enough for any menu, and an end to a menu that holds itself.
    if depth > 4 || !node.ctx.holds(subject) {
        return None;
    }
    let (label, access) = mnemonic(&node.label);
    match &node.body {
        Body::Menu(ids) => {
            let children: Vec<Entry> = ids
                .iter()
                .filter_map(|id| nodes.iter().find(|n| n.id == *id))
                .filter_map(|n| row(n, nodes, selection, subject, depth + 1))
                .collect();
            (!children.is_empty()).then_some(Entry::Submenu { label, children })
        }
        Body::Action {
            selection: for_selection,
            location,
            profiles,
        } => {
            let wanted = if selection.background() {
                *location
            } else {
                *for_selection
            };
            if !wanted {
                return None;
            }
            // The first profile that fits is the one that runs.
            let profile = profiles.iter().find(|p| p.ctx.holds(subject))?;
            Some(Entry::Action {
                label,
                access,
                icon: node.icon.clone(),
                launches: launches(profile, selection, subject),
            })
        }
    }
}

/// What `profile` starts: once for all the items when its command takes a list, else once for
/// each item.
fn launches(profile: &Profile, selection: &Selection<'_>, subject: &Subject<'_>) -> Vec<Launch> {
    let dir = expand(&profile.dir, 0, subject, false);
    let dir = if dir.is_empty() {
        selection.folder.to_path_buf()
    } else {
        PathBuf::from(dir)
    };
    let times = if is_singular(&profile.exec) {
        subject.items.len()
    } else {
        1
    };
    (0..times)
        .filter_map(|i| {
            Some(Launch {
                line: shell_words(&expand(&profile.exec, i, subject, true))?,
                dir: dir.clone(),
                env: Vec::new(),
                terminal: profile.terminal,
            })
        })
        .collect()
}

/// Whether a command is of the singular form: its first code that says is for one item (`%f`)
/// and not a list (`%F`).
fn is_singular(exec: &str) -> bool {
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        match chars.next() {
            Some('b' | 'd' | 'f' | 'm' | 'o' | 'u' | 'w' | 'x') => return true,
            Some('B' | 'D' | 'F' | 'M' | 'O' | 'U' | 'W' | 'X') => return false,
            _ => {}
        }
    }
    false
}

/// `template`'s codes filled in, for item `i` where a code is for one item. With `quoted` each
/// name put in is quoted for the shell; types and the port never are.
fn expand(template: &str, i: usize, subject: &Subject<'_>, quoted: bool) -> String {
    let items = subject.items;
    let name = |item: &Item| {
        item.path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    };
    let split = |item: &Item| -> (String, String) {
        let name = name(item);
        match name.rsplit_once('.') {
            Some((first, ext)) => (first.to_owned(), ext.to_owned()),
            None => (name, String::new()),
        }
    };
    let dir = |item: &Item| {
        item.path
            .parent()
            .map_or_else(|| "/".to_owned(), |p| p.to_string_lossy().into_owned())
    };
    let path = |item: &Item| item.path.to_string_lossy().into_owned();
    let put = |text: String| {
        if quoted {
            format!("'{}'", text.replace('\'', "'\\''"))
        } else {
            text
        }
    };
    let one = |each: &dyn Fn(&Item) -> String| {
        items
            .get(i)
            .map_or_else(String::new, |item| put(each(item)))
    };
    let list = |each: &dyn Fn(&Item) -> String| {
        items
            .iter()
            .map(|item| put(each(item)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut out = String::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(code) = chars.next() else {
            out.push('%');
            break;
        };
        match code {
            '%' => out.push('%'),
            'b' => out.push_str(&one(&name)),
            'B' => out.push_str(&list(&name)),
            'c' => out.push_str(&items.len().to_string()),
            'd' => out.push_str(&one(&dir)),
            'D' => out.push_str(&list(&dir)),
            'f' => out.push_str(&one(&path)),
            'F' => out.push_str(&list(&path)),
            'm' => out.push_str(
                subject
                    .lineages
                    .get(i)
                    .and_then(|l| l.first())
                    .map_or("", String::as_str),
            ),
            'M' => out.push_str(
                &(0..items.len())
                    .map(|n| subject.mime_of(n))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            's' => out.push_str(&put("file".to_owned())),
            'u' => out.push_str(&one(&|item| file_uri(&item.path))),
            'U' => out.push_str(&list(&|item| file_uri(&item.path))),
            'w' => out.push_str(&one(&|item| split(item).0)),
            'W' => out.push_str(&list(&|item| split(item).0)),
            'x' => out.push_str(&one(&|item| split(item).1)),
            'X' => out.push_str(&list(&|item| split(item).1)),
            // Host, user and port: a local file has none. `%o` and `%O` only choose the form.
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[String] = &[];

    fn all(_: &str) -> bool {
        true
    }

    fn item(path: &str, is_dir: bool) -> Item {
        Item {
            path: path.into(),
            is_dir,
        }
    }

    fn types(item: &Item) -> Vec<String> {
        let name = item.path.to_string_lossy();
        let mut out = if item.is_dir {
            vec!["inode/directory".to_owned()]
        } else if name.ends_with(".png") {
            vec!["image/png".to_owned()]
        } else if name.ends_with(".txt") {
            vec!["text/plain".to_owned()]
        } else {
            vec!["application/zip".to_owned()]
        };
        if !item.is_dir {
            out.push("application/octet-stream".to_owned());
        }
        out
    }

    /// `data/actions/open-terminal-here.desktop` of caja-actions 1.27.0 (the translations cut
    /// to two): it ships turned off, so a package doesn't add it to every menu.
    const OPEN_TERMINAL_HERE: &str = "\
[Desktop Entry]
Type=Action
TargetLocation=true
Icon[en]=/usr/share/icons/mate/24x24/apps/mate-terminal.png
Icon[C]=/usr/share/icons/mate/24x24/apps/mate-terminal.png
Tooltip[en]=Open a terminal if the current location
Tooltip[C]=Open a terminal if the current location
Name[en]=Open a terminal here
Name[C]=Open a terminal here
Name[zh_TW]=在此開啟終端機
ToolbarLabel[en]=Open a terminal here
ToolbarLabel[C]=Open a terminal here
Profiles=profile-zero;
TargetToolbar=true
Enabled = false

[X-Action-Profile profile-zero]
Exec=mate-terminal --working-directory=%f
Name[en]=Default profile
Name[C]=Default profile
MimeTypes=inode/directory;
";

    /// `data/actions/my-first-na-menu.desktop` (names and icons cut): a menu of three actions
    /// that the package ships off.
    const MY_FIRST_MENU: &str = "\
[Desktop Entry]
Type=Menu
ItemsList=my-first-na-action;show-na-parameters;open-terminal-here;
Name[en]=My First Caja-Actions menu
Name[C]=My First Caja-Actions menu
Enabled = false
";

    /// `data/actions/show-na-parameters.desktop`: a file from before a version 2 (its one
    /// profile is named for that), whose command shows what each code gives.
    const SHOW_PARAMETERS: &str = "\
[Desktop Entry]
Type=Action
Profiles=profile-pre-v2;
Name[en]=Display Caja-Actions Parameters
Name[C]=Display Caja-Actions Parameters
TargetLocation=true
TargetToolbar=true
Enabled = false

[X-Action-Profile profile-pre-v2]
Exec=matedialog --list --text=\"parameters\" --column=\"Parameter\" \"count selection\" %%c \"%c\" \"(first) filename\" %%f \"%f\" \"filenames\" %%F \"%F\" --height=370
";

    fn on(text: &str) -> String {
        text.replace("Enabled = false", "Enabled = true")
    }

    fn node(text: &str, id: &str) -> Node {
        parse(&on(text), id, NONE, &all).expect("a node")
    }

    fn launched(entry: &Entry) -> Vec<Vec<String>> {
        let Entry::Action { launches, .. } = entry else {
            panic!("not an action: {entry:?}")
        };
        launches
            .iter()
            .map(|l| {
                l.line
                    .iter()
                    .map(|w| w.to_string_lossy().into_owned())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_files_caja_actions_ships_are_off_until_turned_on() {
        assert!(parse(OPEN_TERMINAL_HERE, "open-terminal-here", NONE, &all).is_none());
        assert!(parse(MY_FIRST_MENU, "my-first-na-menu", NONE, &all).is_none());
        let terminal = node(OPEN_TERMINAL_HERE, "open-terminal-here");
        assert_eq!(terminal.label, "Open a terminal here");
        assert_eq!(
            terminal.icon.as_deref(),
            Some("/usr/share/icons/mate/24x24/apps/mate-terminal.png")
        );
        let Body::Action {
            selection,
            location,
            profiles,
        } = &terminal.body
        else {
            panic!()
        };
        // Selected folders (the default) and the folder's empty space.
        assert!(*selection && *location);
        assert_eq!(profiles[0].exec, "mate-terminal --working-directory=%f");
        assert_eq!(profiles[0].dir, "%d");
        assert_eq!(profiles[0].ctx.mime_types, ["inode/directory"]);
        let tw = ["zh_TW".to_owned()];
        let named = parse(&on(OPEN_TERMINAL_HERE), "x", &tw, &all).expect("node");
        assert_eq!(named.label, "在此開啟終端機");
    }

    #[test]
    fn an_action_runs_for_its_folder_in_a_folders_empty_space() {
        let nodes = [node(OPEN_TERMINAL_HERE, "open-terminal-here")];
        let folder = Path::new("/home/me/a b");
        let space = Selection { items: &[], folder };
        let rows = rows(&nodes, &space, &types, Probe::Ask);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            launched(&rows[0]),
            [["mate-terminal", "--working-directory=/home/me/a b"]],
        );
        // Run in the folder's folder, as `%d` is of the folder it is for.
        let Entry::Action { launches, .. } = &rows[0] else {
            panic!()
        };
        assert_eq!(launches[0].dir, Path::new("/home/me"));

        // Selected, a folder fits and a file doesn't.
        let dirs = [item("/home/me/a b/d", true)];
        let sel = Selection {
            items: &dirs,
            folder,
        };
        assert_eq!(rows_of(&nodes, &sel).len(), 1);
        let files = [item("/home/me/a b/f.txt", false)];
        let sel = Selection {
            items: &files,
            folder,
        };
        assert!(rows_of(&nodes, &sel).is_empty());
    }

    fn rows_of(nodes: &[Node], selection: &Selection<'_>) -> Vec<Entry> {
        rows(nodes, selection, &types, Probe::Ask)
    }

    #[test]
    fn a_menu_holds_its_actions_and_a_list_command_runs_once() {
        let menu = node(MY_FIRST_MENU, "my-first-na-menu");
        let parameters = node(SHOW_PARAMETERS, "show-na-parameters");
        let terminal = node(OPEN_TERMINAL_HERE, "open-terminal-here");
        let nodes = [menu, parameters, terminal];
        let folder = Path::new("/p");
        let space = Selection { items: &[], folder };
        let rows = rows_of(&nodes, &space);
        // The two actions are in the menu, none apart from it; the one that isn't a file is
        // there and the missing `my-first-na-action` is not.
        assert_eq!(rows.len(), 1);
        let Entry::Submenu { label, children } = &rows[0] else {
            panic!("{rows:?}")
        };
        assert_eq!(label, "My First Caja-Actions menu");
        assert_eq!(children.len(), 2);
        // `%%c` is a percent sign and `c`; `%c` a count; `%f` and `%F` on the folder.
        assert_eq!(
            launched(&children[0]),
            [[
                "matedialog",
                "--list",
                "--text=parameters",
                "--column=Parameter",
                "count selection",
                "%c",
                "1",
                "(first) filename",
                "%f",
                // Quoted by the code, as the file's own quotes are around it too.
                "'/p'",
                "filenames",
                "%F",
                "'/p'",
                "--height=370",
            ]],
        );
    }

    #[test]
    fn contexts_decide_what_each_item_must_be() {
        let text = |keys: &str| {
            format!(
                "[Desktop Entry]\nType=Action\nProfiles=p;\nName=A\n\n\
                 [X-Action-Profile p]\nExec=run %f\n{keys}\n"
            )
        };
        let fits = |keys: &str, items: &[Item]| {
            let nodes = [parse(&text(keys), "a", NONE, &all).expect("node")];
            let sel = Selection {
                items,
                folder: Path::new("/p"),
            };
            !rows_of(&nodes, &sel).is_empty()
        };
        let png = [item("/p/a.png", false)];
        let two = [item("/p/a.png", false), item("/p/b.txt", false)];
        let dir = [item("/p/d", true)];

        assert!(fits("", &png));
        assert!(!fits("SelectionCount==2", &png));
        assert!(fits("SelectionCount==2", &two));
        assert!(fits("SelectionCount=<2", &png) && !fits("SelectionCount=<2", &two));
        assert!(fits("SelectionCount=", &png), "an empty count is no check");

        assert!(fits("MimeTypes=image/*;", &png) && !fits("MimeTypes=image/*;", &two));
        assert!(fits("MimeTypes=allfiles;", &two) && !fits("MimeTypes=allfiles;", &dir));
        assert!(fits("MimeTypes=*/*;", &dir));
        // Allowed and forbidden types: all but text.
        let not_text = "MimeTypes=allfiles;!text/plain;";
        assert!(fits(not_text, &png) && !fits(not_text, &two));
        assert!(
            !fits("MimeTypes=!text/plain;", &png),
            "forbidding alone allows nothing"
        );
        // A type's parents count.
        assert!(fits("MimeTypes=application/octet-stream;", &png));

        assert!(fits("Basenames=*.png;", &png) && !fits("Basenames=*.png;", &two));
        assert!(!fits("Basenames=*.PNG;", &png));
        assert!(fits("Basenames=*.PNG;\nMatchcase=false", &png));
        assert!(fits("Basenames=*;!b*;", &png) && !fits("Basenames=*;!b*;", &two));

        assert!(fits("Schemes=file;", &png) && !fits("Schemes=sftp;smb;", &png));
        assert!(!fits("Schemes=!file;", &png));

        assert!(fits("Folders=/p;", &png) && !fits("Folders=/q;", &png));
        assert!(fits("Folders=/p;!/q;", &png));
        assert!(!fits("Folders=/p;!/p;", &png));

        assert!(fits("Capabilities=Local;", &png) && !fits("Capabilities=!Local;", &png));
        assert!(
            !fits("Capabilities=Readable;", &png),
            "the file isn't there"
        );

        // Caja-actions never shows what asks to be shown if registered.
        assert!(!fits("ShowIfRegistered=org.example.App", &png));
        // The conditions that ask the system: a program that prints `true` and one that doesn't.
        assert!(fits("ShowIfTrue=echo -n true", &png) && !fits("ShowIfTrue=echo no", &png));
        assert!(!fits("ShowIfRunning=/usr/bin/nosuchprogram", &png));
    }

    #[test]
    fn desktops_and_programs_limit_what_is_shown() {
        let text = |keys: &str| {
            format!(
                "[Desktop Entry]\nType=Action\nName=A\n{keys}\nProfiles=p;\n\n[X-Action-Profile p]\nExec=x\n"
            )
        };
        let missing = |p: &str| p != "missing";
        assert!(parse(&text("TryExec=missing"), "a", NONE, &missing).is_none());
        assert!(parse(&text("TryExec=present"), "a", NONE, &missing).is_some());
        // `Minimized` and `Maximized` start nothing in caja-actions.
        let min = text("").replace("Exec=x", "Exec=x\nExecutionMode=Minimized");
        assert!(parse(&min, "a", NONE, &all).is_none());
        let term = text("").replace("Exec=x", "Exec=x\nExecutionMode=Terminal");
        let node = parse(&term, "a", NONE, &all).expect("node");
        let Body::Action { profiles, .. } = &node.body else {
            panic!()
        };
        assert!(profiles[0].terminal);
        // Not for a desktop it isn't named for.
        let only = parse(&text("OnlyShowIn=NoSuchDesktop;"), "a", NONE, &all).expect("node");
        let items = [item("/p/a", false)];
        let subject = Subject {
            items: &items,
            lineages: vec![types(&items[0])],
            probe: Probe::Ask,
        };
        assert!(!only.ctx.holds(&subject));
        let not = parse(&text("NotShowIn=NoSuchDesktop;"), "a", NONE, &all).expect("node");
        assert!(not.ctx.holds(&subject));
    }

    #[test]
    fn commands_take_each_item_or_the_list() {
        let items = [item("/p/it's a.tar.gz", false), item("/q/.bashrc", false)];
        let subject = Subject {
            items: &items,
            lineages: items.iter().map(types).collect(),
            probe: Probe::Ask,
        };
        assert!(is_singular("run %f") && is_singular("run %%F %f"));
        assert!(!is_singular("run %F") && !is_singular("run") && !is_singular("n %c"));
        let at = |t: &str, i: usize, quoted: bool| expand(t, i, &subject, quoted);
        assert_eq!(at("%f", 0, true), "'/p/it'\\''s a.tar.gz'");
        assert_eq!(at("%f", 1, false), "/q/.bashrc");
        assert_eq!(at("%F", 0, true), "'/p/it'\\''s a.tar.gz' '/q/.bashrc'");
        assert_eq!(
            at("%b|%d|%w|%x", 0, false),
            "it's a.tar.gz|/p|it's a.tar|gz"
        );
        assert_eq!(at("%w|%x", 1, false), "|bashrc");
        assert_eq!(at("%W|%X", 0, false), "it's a.tar |gz bashrc");
        assert_eq!(
            at("%m|%M", 0, true),
            "application/zip|application/zip application/zip"
        );
        assert_eq!(at("%c %s %h %n %p %o%O 100%%", 0, false), "2 file     100%");
        assert_eq!(at("%u", 1, false), "file:///q/.bashrc");
    }

    #[test]
    fn a_singular_command_runs_for_each_item_and_a_plural_one_once() {
        let node = |exec: &str| {
            let text = format!(
                "[Desktop Entry]\nType=Action\nName=A\nProfiles=p;\n\n\
                 [X-Action-Profile p]\nExec={exec}\nPath=/work\n"
            );
            parse(&text, "a", NONE, &all).expect("node")
        };
        let items = [item("/p/a.png", false), item("/p/b.png", false)];
        let sel = Selection {
            items: &items,
            folder: Path::new("/p"),
        };
        let each = rows_of(&[node("view %f")], &sel);
        assert_eq!(
            launched(&each[0]),
            [["view", "/p/a.png"], ["view", "/p/b.png"]]
        );
        let once = rows_of(&[node("view %F")], &sel);
        assert_eq!(launched(&once[0]), [["view", "/p/a.png", "/p/b.png"]]);
        let Entry::Action { launches, .. } = &once[0] else {
            panic!()
        };
        assert_eq!(launches[0].dir, Path::new("/work"));
    }
}
