// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's own commands (#218, #303, #1353, #1411): a name, a command line (`external.rs`,
//! [`Use::Items`]) and what it is for. Each is a row of the context menus, a command of the command
//! palette and can be given a shortcut (`explorer/custom.rs` runs them); Settings › Context menu
//! adds, edits and removes them.
//!
//! What a command runs is a program outside Arke, in the folder its items are in. Arke starts it
//! and is done: it doesn't wait, read what it writes or run it by itself. The integration API
//! neither lists nor runs them, and settings brought in from a file say which commands they have
//! before any is added.

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use arke_core::thumbs::Thumbnail;
use gpui::Action;
use parking_lot::Mutex;
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::external::{Command, TemplateError, Use};
use crate::settings::Settings;
use crate::shell::{Shell, ShellError};

/// Before a command's id, in the menus' layout, the hidden entries and the shortcuts.
const KEY: &str = "cmd:";

/// Runs the command of this key on what is selected (`commands.rs` makes it).
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = explorer, no_json)]
pub(crate) struct RunCustomCommand(pub(crate) &'static str);

/// One command, as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CustomCommand {
    /// What the menus' layout and the shortcuts know it by: stays as it is renamed.
    pub(crate) id: String,
    pub(crate) name: String,
    /// The program and its arguments, with placeholders.
    pub(crate) run: String,
    /// What it is offered on: files, folders, and the empty space of a folder.
    pub(crate) files: bool,
    pub(crate) folders: bool,
    pub(crate) background: bool,
    /// The files it is for, by extension (lower case, without the dot): every file when empty.
    pub(crate) types: Vec<String>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, Value>,
}

impl Default for CustomCommand {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            run: String::new(),
            files: true,
            folders: true,
            background: false,
            types: Vec::new(),
            other: serde_json::Map::new(),
        }
    }
}

impl CustomCommand {
    /// Its key in the menus' layout, the hidden entries and the shortcuts.
    pub(crate) fn key(&self) -> &'static str {
        intern(&format!("{KEY}{}", self.id))
    }

    /// The command line, read.
    pub(crate) fn parsed(&self) -> Result<Command, TemplateError> {
        Command::parse(&self.run, Use::Items).unwrap_or(Err(TemplateError::NoProgram))
    }

    /// Whether it is offered on `targets` (each with whether it is a folder), nothing being the
    /// empty space of a folder.
    pub(crate) fn suits(&self, targets: &[(PathBuf, bool)]) -> bool {
        if targets.is_empty() {
            return self.background;
        }
        if targets.len() > 1 && self.parsed().is_ok_and(|command| command.takes_one()) {
            return false;
        }
        targets.iter().all(|(path, folder)| {
            if *folder {
                self.folders
            } else {
                self.files && (self.types.is_empty() || self.is_type(path))
            }
        })
    }

    fn is_type(&self, path: &Path) -> bool {
        // By the end of the name, so `tar.gz` is a type too.
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().to_lowercase());
        self.types.iter().any(|ext| {
            name.strip_suffix(ext.as_str())
                .is_some_and(|rest| rest.ends_with('.'))
        })
    }

    /// Whether `other` does the same thing, whatever its id.
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Self {
            id: String::new(),
            ..self.clone()
        } == Self {
            id: String::new(),
            ..other.clone()
        }
    }
}

/// `text` as file types: what is between commas, semicolons and spaces, in lower case, without
/// `*` and the first dot.
pub(crate) fn types_of(text: &str) -> Vec<String> {
    let mut types = Vec::new();
    for word in text.split([',', ';', ' ']) {
        let word = word
            .trim()
            .trim_start_matches('*')
            .trim_start_matches('.')
            .to_lowercase();
        if !word.is_empty() && !types.contains(&word) {
            types.push(word);
        }
    }
    types
}

/// An id no command of `commands` has.
pub(crate) fn new_id(commands: &[CustomCommand]) -> String {
    let mut at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_micros());
    loop {
        let id = format!("{at:x}");
        if commands.iter().all(|c| c.id != id) {
            return id;
        }
        at += 1;
    }
}

/// Adds a command of the settings file to `commands`; one written by hand without an id gets one
/// made from what it says, the same every time. `false` for one that can't be used: it can't be
/// read, has no name or command line, or has the id of one before it.
pub(crate) fn read(entry: &Value, commands: &mut Vec<CustomCommand>) -> bool {
    let Ok(mut command) = CustomCommand::deserialize(entry) else {
        return false;
    };
    if command.name.trim().is_empty() || command.run.trim().is_empty() {
        return false;
    }
    if command.id.is_empty() {
        let mut hash = std::hash::DefaultHasher::new();
        (&command.name, &command.run).hash(&mut hash);
        command.id = format!("{:x}", hash.finish());
    }
    if commands.iter().any(|c| c.id == command.id) {
        return false;
    }
    command.types = types_of(&command.types.join(","));
    commands.push(command);
    true
}

/// `text` for as long as Arke runs: the menus, the layout and the key map hold keys as
/// `&'static str`. Each text is kept once.
pub(crate) fn intern(text: &str) -> &'static str {
    static KEPT: LazyLock<Mutex<HashMap<String, &'static str>>> = LazyLock::new(Mutex::default);
    (KEPT.lock().entry(text.to_owned())).or_insert_with(|| Box::leak(text.into()))
}

/// Whether `key` is one of a custom command.
pub(crate) fn is_key(key: &str) -> bool {
    key.starts_with(KEY)
}

/// The command of `key` in `commands`.
pub(crate) fn find<'a>(commands: &'a [CustomCommand], key: &str) -> Option<&'a CustomCommand> {
    let id = key.strip_prefix(KEY)?;
    commands.iter().find(|c| c.id == id)
}

/// The keys of `commands`, in order.
pub(crate) fn keys(commands: &[CustomCommand]) -> Vec<&'static str> {
    commands.iter().map(CustomCommand::key).collect()
}

/// The icon of `program`, as a command line or an "Open with" app names it (variables too), at
/// `px` pixels. Reads the disk: off the UI thread.
pub(crate) fn program_icon(shell: &dyn Shell, program: &Path, px: u32) -> Option<Thumbnail> {
    match program.to_str().filter(|text| text.contains('%')) {
        Some(text) => shell.icon_resource(Path::new(&shell.expand_env(text)), 0, px),
        None => shell.icon_resource(program, 0, px),
    }
}

/// A command removed from the settings, with all they had about it, so it can be put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Removed {
    pub(crate) command: CustomCommand,
    /// Where it was among the commands.
    at: usize,
    /// Where it was in the menus' layout, when that places it.
    placed: Option<usize>,
    hidden: bool,
    shortcut: Option<Vec<String>>,
}

/// Removes the command `id` from `s`, and with it its shortcut, its place in the menus and that it
/// was turned off there.
pub(crate) fn remove(s: &mut Settings, id: &str) -> Option<Removed> {
    let at = s.commands.iter().position(|c| c.id == id)?;
    let command = s.commands.remove(at);
    let key = command.key();
    let placed = s.menu_layout.iter().position(|k| k == key);
    s.menu_layout.retain(|k| k != key);
    let hidden = s.menu_hidden.iter().any(|k| k == key);
    s.menu_hidden.retain(|k| k != key);
    Some(Removed {
        command,
        at,
        placed,
        hidden,
        shortcut: s.shortcuts.remove(key),
    })
}

impl Removed {
    /// Puts the command back where it was.
    pub(crate) fn put_back(self, s: &mut Settings) {
        let key = self.command.key();
        if s.commands.iter().any(|c| c.id == self.command.id) {
            return;
        }
        if let Some(at) = self.placed {
            let at = at.min(s.menu_layout.len());
            s.menu_layout.insert(at, key.to_owned());
        }
        if self.hidden {
            s.menu_hidden.push(key.to_owned());
        }
        if let Some(shortcut) = self.shortcut {
            s.shortcuts.insert(key.to_owned(), shortcut);
        }
        let at = self.at.min(s.commands.len());
        s.commands.insert(at, self.command);
    }
}

/// What stops `error`'s command line from being run, in the user's words.
pub(crate) fn problem(error: &TemplateError) -> String {
    match error {
        TemplateError::NoProgram => t!("owncmd.no_program"),
        TemplateError::Unknown(name) => t!("owncmd.unknown", name = name),
        TemplateError::Unclosed | TemplateError::Unopened => t!("owncmd.braces"),
        other => return other.to_string(),
    }
    .into_owned()
}

/// Why a command didn't start, in the user's words.
pub(crate) fn not_started(error: &ShellError) -> String {
    match error {
        ShellError::Io(err) if err.kind() == std::io::ErrorKind::ArgumentListTooLong => {
            t!("owncmd.too_many").into_owned()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// More items than a command line holds: said in words that help, not the system's.
    #[test]
    fn too_many_items_are_told_apart() {
        let long = std::io::Error::from(std::io::ErrorKind::ArgumentListTooLong);
        let said = not_started(&long.into());
        assert_eq!(said, t!("owncmd.too_many"));
        assert!(said.contains("{list}"), "names what helps: {said}");
        let gone = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(not_started(&gone.into()), "entity not found");
    }

    fn command(run: &str) -> CustomCommand {
        CustomCommand {
            id: "1".into(),
            name: "Do it".into(),
            run: run.into(),
            ..CustomCommand::default()
        }
    }

    fn targets(items: &[(&str, bool)]) -> Vec<(PathBuf, bool)> {
        items
            .iter()
            .map(|(path, folder)| (PathBuf::from(path), *folder))
            .collect()
    }

    #[test]
    fn a_command_is_offered_on_what_it_is_for() {
        let file = targets(&[(r"C:\a.txt", false)]);
        let folder = targets(&[(r"C:\b", true)]);
        let both = targets(&[(r"C:\a.txt", false), (r"C:\b", true)]);
        let any = command("x {sources}");
        assert!(any.suits(&file) && any.suits(&folder) && any.suits(&both));
        assert!(!any.suits(&[]), "not on empty space unless asked for");
        let files = CustomCommand {
            folders: false,
            background: true,
            ..command("x {sources}")
        };
        assert!(files.suits(&file) && !files.suits(&both) && files.suits(&[]));
        // One about `{file}` is for one item.
        let one = command("x {file}");
        assert!(one.suits(&file) && !one.suits(&both));
    }

    #[test]
    fn file_types_are_the_end_of_the_name() {
        let mut only = command("x {sources}");
        only.types = types_of("*.PNG, .jpg;tar.gz  png");
        assert_eq!(only.types, ["png", "jpg", "tar.gz"]);
        let suits = |name: &str| only.suits(&[(PathBuf::from(r"C:\").join(name), false)]);
        assert!(suits("a.png") && suits("B.JPG") && suits("x.tar.gz"));
        assert!(!suits("a.gz") && !suits("png") && !suits("apng"));
        assert!(only.suits(&[(PathBuf::from(r"C:\folder"), true)]));
    }

    /// One bad entry in a file edited by hand costs that entry, not the settings.
    #[test]
    fn a_broken_entry_is_left_out() {
        let value = serde_json::json!([
            {"name": "One", "run": "a.exe {file}", "types": [".PNG"]},
            {"name": "", "run": "b.exe"},
            {"name": "Two", "run": 5},
            "three",
            {"id": "4", "name": "Four", "run": "d.exe", "later": true},
            {"id": "4", "name": "Again", "run": "e.exe"}
        ]);
        let read_all = || {
            let mut commands = Vec::new();
            let used: Vec<bool> = (value.as_array().unwrap().iter())
                .map(|entry| read(entry, &mut commands))
                .collect();
            (commands, used)
        };
        let (commands, used) = read_all();
        assert_eq!(used, [true, false, false, false, true, false]);
        let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["One", "Four"]);
        assert_eq!(commands[0].types, ["png"]);
        assert!(!commands[0].id.is_empty());
        assert_eq!(read_all().0[0].id, commands[0].id);
        assert_eq!(commands[1].other["later"], true, "kept as it was");
    }

    #[test]
    fn a_key_finds_its_command() {
        let commands = vec![command("x")];
        let key = commands[0].key();
        assert!(is_key(key) && !is_key("open"));
        assert_eq!(find(&commands, key), Some(&commands[0]));
        assert_eq!(find(&commands, "cmd:2"), None);
        assert_ne!(
            new_id(&commands),
            new_id(&[]),
            "ids differ by when they are made"
        );
    }
}
