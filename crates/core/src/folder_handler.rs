// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Open folders in Arke" at the shell level: registers Arke as the folder handler for the current
//! Windows account, and undoes it exactly.
//!
//! The per-user way the Files app uses (`HKCU` only, nothing outside `Software\Classes`):
//! - `Folder\shell\open\command` and `Folder\shell\explore\command` run `"<arke.exe>" "%1"`, with
//!   `DelegateExecute` set to Arke's COM class once it was checked to work ([`VerbMode::Com`]), or
//!   empty so the shell runs the command line instead of its stock handler ([`VerbMode::Command`]).
//!   Every way the shell opens a folder, including `SHOpenFolderAndSelectItems` ("Show in folder" of
//!   browsers and editors), goes through these verbs, so no File Explorer window is created.
//!   The COM class can be registered on its own first ([`register_com_class`]), so the verbs go
//!   straight to COM mode without ever holding an empty `DelegateExecute` on the way (#540).
//! - `Folder\shell\opennewwindow\command`, File Explorer's own "Open in new window", the same way
//!   but with `--new-window`: a window of Arke's of its own, whatever "single window" says. Without
//!   it File Explorer opened its window first, which Arke then took over (#1528). Under `Directory`
//!   and `Drive` the shell lists the verb but runs `Folder`'s.
//! - The same verb of the places Win+E and the taskbar's icon open ([`HOME_CLSIDS`]), as Windows
//!   has it under `Folder`: a folder's own class comes before `Folder`, so they stay File Explorer's
//!   and never reach Arke. Without these values Win+E went to Arke and back (19045: some 20 ms more,
//!   and Arke started for it when it wasn't running). They stay after Arke while somebody else has
//!   a value in the verb's key ([`keep_home_verbs`]).
//! - Win+E: `CLSID\{52205fd8-...}\shell\opennewwindow\command` with an empty `DelegateExecute`
//!   runs `"<arke.exe>" --home`. Only on request ([`apply_scoped`]): File Explorer started from the
//!   taskbar or Start runs the same verb, so this also replaces File Explorer started on purpose.
//!
//! `Folder` also covers Control Panel and other virtual folders, so `arke.exe` hands everything it
//! cannot show to `explorer.exe` (see `takeover::route_argument`).
//!
//! Everything goes through the [`Registry`] trait (the app implements it with the Win32 registry
//! API; tests use [`MemoryRegistry`]) and the [`BackupStore`] trait (the previous values are saved
//! to `%APPDATA%\Arke\folder-handler-backup.json` before the first write). Turning it off puts
//! every value back exactly as it was and deletes only the keys Arke created. All operations are
//! idempotent and safe to repeat after a partial run.

pub mod machine;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Where every key Arke touches lives, relative to `HKEY_CURRENT_USER`.
pub const CLASSES: &str = r"Software\Classes";
/// File name of the backup, inside Arke's settings folder.
pub const BACKUP_FILE: &str = "folder-handler-backup.json";
/// `REG_SZ`.
pub const REG_SZ: u32 = 1;
/// `REG_DWORD`.
const REG_DWORD: u32 = 4;

/// The Win+E handler's class id.
const WIN_E_CLSID: &str = "{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
/// Arke's own folder-open COM class: the folder verbs' `DelegateExecute` when it works (#340).
/// The shell then calls the running Arke over COM, or COM starts `arke.exe -Embedding`, instead of
/// the caller starting `arke.exe "%1"` itself, which some programs can't (they block every
/// program they would start).
pub const ARKE_CLSID: &str = "{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";
/// The verb of File Explorer's "Open in new window" (#1528). The shell tells Arke's COM class
/// which verb it was made for by this name.
pub const NEW_WINDOW_VERB: &str = "opennewwindow";
/// What follows the exe in the command of a verb that opens a folder.
const OPEN_ARGS: &str = r#" "%1""#;
/// ... and in [`NEW_WINDOW_VERB`]'s.
const NEW_WINDOW_ARGS: &str = r#" --new-window "%1""#;
/// Verbs of the `Folder` class that open a folder, with what follows the exe in their commands.
const FOLDER_VERBS: [(&str, &str); 3] = [
    ("open", OPEN_ARGS),
    ("explore", OPEN_ARGS),
    (NEW_WINDOW_VERB, NEW_WINDOW_ARGS),
];
/// The places Win+E opens: Quick access (Windows 10), Home (Windows 11) and This PC.
const HOME_CLSIDS: [&str; 3] = [
    "{679f85cb-0220-4080-b29b-5540cc05aab6}",
    "{f874310e-b6b7-47dc-bc84-b9e6b38f5903}",
    "{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
];
/// The shell's own handler of the folder verbs.
const STOCK_CLSID: &str = "{11dbb47c-a525-400b-9e80-a54615a090c0}";

/// The key of a `Folder` verb's command.
fn verb_key(verb: &str) -> String {
    classes_key(&format!(r"Folder\shell\{verb}\command"))
}

/// The key of [`NEW_WINDOW_VERB`] of a place of [`HOME_CLSIDS`].
fn home_key(clsid: &str) -> String {
    classes_key(&format!(r"CLSID\{clsid}\shell\{NEW_WINDOW_VERB}"))
}

/// How the folder verbs reach Arke: what their `DelegateExecute` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerbMode {
    /// Arke's class id ([`ARKE_CLSID`]): the shell calls Arke over COM. Only once it was checked
    /// to work.
    Com,
    /// Empty: the shell runs the command line instead of its stock handler.
    Command,
}

/// Why registering or restoring failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A registry call failed.
    #[error("registry: {0}")]
    Registry(String),
    /// The backup could not be read or written.
    #[error("backup: {0}")]
    Backup(String),
    /// A key outside `HKCU\Software\Classes` was about to be touched.
    #[error("refusing to touch a key outside Software\\Classes: {0}")]
    Outside(String),
    /// Not a path COM can start: not an absolute `.exe` path, or one with a quote in it.
    #[error("not an exe path COM can start: {0}")]
    NotAnExe(String),
}

/// A registry value as stored: its type and raw bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegValue {
    /// `REG_*` type.
    pub kind: u32,
    /// Raw data.
    #[serde(with = "hex")]
    pub data: Vec<u8>,
}

impl RegValue {
    /// A `REG_SZ` value.
    #[must_use]
    pub fn sz(text: &str) -> Self {
        let data = text
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        Self { kind: REG_SZ, data }
    }

    /// A `REG_DWORD` value.
    fn dword(number: u32) -> Self {
        Self {
            kind: REG_DWORD,
            data: number.to_le_bytes().to_vec(),
        }
    }

    /// The text of a `REG_SZ` value (without the terminator).
    #[must_use]
    pub fn as_sz(&self) -> Option<String> {
        if self.kind != REG_SZ || !self.data.len().is_multiple_of(2) {
            return None;
        }
        let units: Vec<u16> = self
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        String::from_utf16(&units[..end]).ok()
    }
}

/// Raw data as a hex string in the JSON backup.
mod hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(data: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&crate::format::hex(data))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        crate::format::from_hex(&text).ok_or_else(|| serde::de::Error::custom("bad hex"))
    }
}

/// The per-user registry, keys relative to `HKEY_CURRENT_USER`. The value name `""` is a key's
/// default value.
pub trait Registry: Send + Sync {
    /// The value, or `None` when the key or the value does not exist.
    ///
    /// # Errors
    /// The registry call failed.
    fn read(&self, key: &str, value: &str) -> Result<Option<RegValue>, Error>;
    /// Whether the key exists.
    ///
    /// # Errors
    /// The registry call failed.
    fn key_exists(&self, key: &str) -> Result<bool, Error>;
    /// Writes the value, creating the key (and its parents) when needed.
    ///
    /// # Errors
    /// The registry call failed.
    fn write(&self, key: &str, value: &str, data: &RegValue) -> Result<(), Error>;
    /// Deletes the value; not an error when it is already gone.
    ///
    /// # Errors
    /// The registry call failed.
    fn delete_value(&self, key: &str, value: &str) -> Result<(), Error>;
    /// Deletes the key when it has no values and no subkeys. `Ok(true)` when it is gone
    /// afterwards, `Ok(false)` when something is still in it.
    ///
    /// # Errors
    /// The registry call failed.
    fn delete_key_if_empty(&self, key: &str) -> Result<bool, Error>;
}

/// Where the backup of the previous values is kept.
pub trait BackupStore: Send + Sync {
    /// The saved backup, `None` when there is none (or it was unreadable and set aside).
    ///
    /// # Errors
    /// The store failed.
    fn load(&self) -> Result<Option<Backup>, Error>;
    /// Saves the backup, replacing the old one.
    ///
    /// # Errors
    /// The store failed.
    fn save(&self, backup: &Backup) -> Result<(), Error>;
    /// Deletes the backup.
    ///
    /// # Errors
    /// The store failed.
    fn remove(&self) -> Result<(), Error>;
}

/// How to recognise a value Arke wrote (as opposed to one somebody else set).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pattern {
    /// Exactly this text, or a `REG_DWORD` of this number. (An Arke before 0.14 only knows the
    /// text, and leaves the number behind when it undoes the registration.)
    Literal(String),
    /// `"<some arke.exe>"` followed by this suffix.
    Command(String),
    /// A folder verb's `DelegateExecute` as Arke writes it: empty (the shell runs the command) or
    /// Arke's class id (the shell calls Arke over COM). Both are Arke's, so switching between them
    /// never takes the other for the value that was there before.
    Delegate,
}

impl Pattern {
    /// Whether `value` is something Arke wrote.
    #[must_use]
    pub fn matches(&self, value: &RegValue) -> bool {
        let Some(text) = value.as_sz() else {
            let number = |text: &String| text.parse().is_ok_and(|n| *value == RegValue::dword(n));
            return matches!(self, Self::Literal(expected) if number(expected));
        };
        match self {
            Self::Literal(expected) => text == *expected,
            Self::Command(suffix) => command_exe(&text, suffix)
                .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().into_owned()))
                .is_some_and(|name| is_arke_exe(&name)),
            Self::Delegate => text.is_empty() || text.eq_ignore_ascii_case(ARKE_CLSID),
        }
    }
}

/// Whether an exe is Arke by its file name: `arke.exe`, or a release download as it comes
/// (`arke-0.1.1.exe`, `arke-0.1.1-arm64.exe`, which is also what winget installs). Only matching
/// `arke.exe` made turning the setting off leave a release exe's values behind as "another
/// program's", and made each update save the previous Arke's command as the value to put back.
#[must_use]
pub fn is_arke_exe(name: &str) -> bool {
    let path = Path::new(name);
    let exe = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    let stem = path
        .file_stem()
        .map_or_default(|s| s.to_string_lossy().to_ascii_lowercase());
    exe && (stem == "arke" || (stem.starts_with("arke-") && stem != "arke-indexd"))
}

/// The exe path inside `"<exe>"<suffix>`.
fn command_exe(text: &str, suffix: &str) -> Option<PathBuf> {
    let rest = text.strip_prefix('"')?;
    let (exe, tail) = rest.split_once('"')?;
    (tail == suffix).then(|| PathBuf::from(exe))
}

/// The exe a registered command points at, if `text` is a command Arke wrote.
#[must_use]
pub fn registered_exe(text: &str) -> Option<PathBuf> {
    [OPEN_ARGS, NEW_WINDOW_ARGS, " --home"]
        .iter()
        .find_map(|suffix| command_exe(text, suffix))
}

/// One value Arke manages.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Spec {
    key: String,
    value: &'static str,
    data: String,
    pattern: Pattern,
    /// Windows' own value, under another key: one that is there already isn't Arke's.
    stock: bool,
}

impl Spec {
    /// As the registry holds it.
    fn data(&self) -> RegValue {
        match self.data.parse() {
            Ok(number) if self.stock => RegValue::dword(number),
            _ => RegValue::sz(&self.data),
        }
    }
}

fn classes_key(rest: &str) -> String {
    format!(r"{CLASSES}\{rest}")
}

/// Every value Arke writes for the exe at `exe`; the Win+E class only with `win_e`. `mode` says
/// how the folder verbs reach Arke; the COM class's registration is written either way, so
/// whether COM works can be checked before the verbs rely on it. The values are written in this
/// order: in COM mode each verb's `DelegateExecute` comes before its command, so no moment has
/// Arke's command under the verb without Arke's class id next to it (#540).
fn specs(exe: &Path, win_e: bool, mode: VerbMode) -> Vec<Spec> {
    // Before the `Folder` verb that they keep Win+E from.
    let mut out: Vec<Spec> = HOME_CLSIDS.iter().flat_map(|id| home_specs(id)).collect();
    for (verb, args) in FOLDER_VERBS {
        let key = verb_key(verb);
        let command = Spec {
            key: key.clone(),
            value: "",
            data: format!(r#""{}"{args}"#, exe.display()),
            pattern: Pattern::Command(args.into()),
            stock: false,
        };
        // Empty: the shell runs the default value instead of the stock handler. Arke's class id:
        // the shell calls Arke over COM; the command stays for callers that ignore it.
        let delegate = Spec {
            key,
            value: "DelegateExecute",
            data: match mode {
                VerbMode::Com => ARKE_CLSID.to_owned(),
                VerbMode::Command => String::new(),
            },
            pattern: Pattern::Delegate,
            stock: false,
        };
        match mode {
            VerbMode::Com => out.extend([delegate, command]),
            VerbMode::Command => out.extend([command, delegate]),
        }
    }
    out.push(com_class_spec(exe));
    if win_e {
        out.extend(win_e_specs(exe));
    }
    out
}

/// "Open in new window" of a place of [`HOME_CLSIDS`], as Windows has it under `Folder` (the same
/// on 19045 and 28000). Its name needs no value: the shell takes it from there. The flag does:
/// without it, or as text, File Explorer opened This PC in the window that was there (19045).
fn home_specs(clsid: &str) -> Vec<Spec> {
    let stock = |key: String, value, data: &str| Spec {
        key,
        value,
        data: data.to_owned(),
        pattern: Pattern::Literal(data.to_owned()),
        stock: true,
    };
    let verb = home_key(clsid);
    vec![
        stock(verb.clone(), "LaunchExplorerFlags", "1"),
        stock(verb.clone(), "OnlyInBrowserWindow", ""),
        stock(verb.clone(), "MultiSelectModel", "Document"),
        stock(format!(r"{verb}\command"), "DelegateExecute", STOCK_CLSID),
    ]
}

/// The registration of Arke's COM class. COM appends `-Embedding` when it starts this.
fn com_class_spec(exe: &Path) -> Spec {
    Spec {
        key: com_class_key(),
        value: "",
        data: format!(r#""{}""#, exe.display()),
        pattern: Pattern::Command(String::new()),
        stock: false,
    }
}

/// The key of Arke's COM class registration.
fn com_class_key() -> String {
    classes_key(&format!(r"CLSID\{ARKE_CLSID}\LocalServer32"))
}

/// Sorts backup entries into the order they are put back in, whatever order the backup lists
/// them in (each build writes it in its own order): every verb's command before its
/// `DelegateExecute`, so no moment has Arke's command without the `DelegateExecute` that goes
/// with it, and the COM class last, after every verb that may name it (#540). The sort is stable,
/// so entries of the same kind keep their order.
fn in_put_back_order(entries: &mut [BackupEntry]) {
    let class = com_class_key();
    entries.sort_by_key(|entry| {
        // 0: a command (the default value), 1: anything else (`DelegateExecute`), 2: the class.
        if entry.key.eq_ignore_ascii_case(&class) {
            2
        } else {
            u8::from(!entry.value.is_empty())
        }
    });
}

/// The Win+E verb's values.
fn win_e_specs(exe: &Path) -> Vec<Spec> {
    let key = classes_key(&format!(r"CLSID\{WIN_E_CLSID}\shell\opennewwindow\command"));
    vec![
        Spec {
            key: key.clone(),
            value: "",
            data: format!(r#""{}" --home"#, exe.display()),
            pattern: Pattern::Command(" --home".into()),
            stock: false,
        },
        // Empty on purpose: the shell then runs the default value instead of the stock handler.
        Spec {
            key,
            value: "DelegateExecute",
            data: String::new(),
            pattern: Pattern::Literal(String::new()),
            stock: false,
        },
    ]
}

/// `key` and every key above it that lies below `Software\Classes`, top first.
fn chain(key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(next) = key[at..].find('\\') {
        at += next;
        if at > CLASSES.len() {
            out.push(key[..at].to_owned());
        }
        at += 1;
    }
    out.push(key.to_owned());
    out
}

fn check_allowed(key: &str) -> Result<(), Error> {
    let prefix = format!(r"{CLASSES}\");
    if key.len() > prefix.len()
        && key.is_char_boundary(prefix.len())
        && key[..prefix.len()].eq_ignore_ascii_case(&prefix)
    {
        Ok(())
    } else {
        Err(Error::Outside(key.to_owned()))
    }
}

/// What was there before Arke wrote a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEntry {
    /// Key, relative to `HKEY_CURRENT_USER`.
    pub key: String,
    /// Value name (`""` is the default value).
    pub value: String,
    /// How to recognise what Arke wrote.
    pub ours: Pattern,
    /// The value that was there; `None` when there was none.
    pub prior: Option<RegValue>,
}

/// Everything needed to undo the registration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    /// Format version.
    pub version: u32,
    /// Values Arke manages and what they were.
    pub entries: Vec<BackupEntry>,
    /// Keys that did not exist before and were created by Arke.
    pub created_keys: Vec<String>,
}

/// What [`apply`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Values written.
    pub written: usize,
    /// Of those, commands that pointed to another (moved or deleted) Arke exe.
    pub repaired: usize,
    /// Win+E values put back because Win+E no longer opens Arke.
    pub dropped: usize,
}

/// What [`restore`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    /// Values put back or removed.
    pub values: usize,
    /// Values left alone because somebody else changed them after Arke.
    pub left_alone: usize,
    /// Verbs of [`HOME_CLSIDS`] that kept Windows' own command, as somebody else's value keeps
    /// their key ([`keep_home_verbs`]).
    pub kept: usize,
    /// There was a backup (otherwise Arke's own values were removed without one).
    pub had_backup: bool,
}

/// Registers Arke (at `exe`) as the folder handler. Safe to call again: only what differs is
/// written, which also repairs a moved exe.
///
/// # Errors
/// A registry or backup call failed. The backup is saved before the first write, so [`restore`]
/// can always undo a partial run.
pub fn apply(reg: &dyn Registry, store: &dyn BackupStore, exe: &Path) -> Result<Applied, Error> {
    apply_scoped(reg, store, exe, true)
}

/// [`apply`], with Win+E (and File Explorer started from the taskbar or Start, which runs the same
/// verb) opening Arke only when `win_e` is set. Without it, Win+E values Arke wrote earlier are put
/// back as they were, so File Explorer started on purpose is File Explorer again.
///
/// # Errors
/// As [`apply`].
pub fn apply_scoped(
    reg: &dyn Registry,
    store: &dyn BackupStore,
    exe: &Path,
    win_e: bool,
) -> Result<Applied, Error> {
    apply_mode(reg, store, exe, win_e, VerbMode::Command)
}

/// [`apply_scoped`], with the folder verbs reaching Arke as `mode` says ([`VerbMode::Com`] only
/// once it was checked to work, see [`ARKE_CLSID`]). The class's registration is written either
/// way. Each value is written straight to what `mode` wants, so going to COM mode after
/// [`register_com_class`] never passes through an empty `DelegateExecute`.
///
/// # Errors
/// As [`apply`].
pub fn apply_mode(
    reg: &dyn Registry,
    store: &dyn BackupStore,
    exe: &Path,
    win_e: bool,
    mode: VerbMode,
) -> Result<Applied, Error> {
    let mut applied = apply_specs(reg, store, &specs(exe, win_e, mode))?;
    if !win_e {
        applied.dropped = drop_win_e(reg, store)?;
    }
    Ok(applied)
}

/// Registers only Arke's COM class (for the exe at `exe`), with its backup entry, and leaves the
/// folder verbs alone: what has to be in place before checking whether COM reaches Arke. Turning
/// the setting off removes it with the rest.
///
/// # Errors
/// As [`apply`].
pub fn register_com_class(
    reg: &dyn Registry,
    store: &dyn BackupStore,
    exe: &Path,
) -> Result<Applied, Error> {
    apply_specs(reg, store, &[com_class_spec(exe)])
}

/// What the per-user registration of Arke's COM class starts, as [`com_server`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComServer {
    /// This exe.
    This,
    /// Another copy of Arke that is still there (the copy that registered last).
    Other(PathBuf),
    /// Nothing is registered.
    Missing,
    /// An exe that is gone: moved, renamed or deleted.
    Gone(PathBuf),
    /// A value Arke doesn't write (another form or type), which COM may not start.
    Broken,
}

/// What the per-user registration of Arke's COM class starts, compared with `exe` (#750, #793).
/// One registry read; `exists` is only asked about an exe other than `exe`.
///
/// # Errors
/// The registry call failed.
pub fn com_server(
    reg: &dyn Registry,
    exe: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<ComServer, Error> {
    let Some(value) = reg.read(&com_class_key(), "")? else {
        return Ok(ComServer::Missing);
    };
    let pattern = com_class_spec(exe).pattern;
    let server = value
        .as_sz()
        .filter(|_| pattern.matches(&value))
        .and_then(|text| command_exe(&text, ""));
    Ok(match server {
        None => ComServer::Broken,
        Some(path) if same_exe(&path, exe) => ComServer::This,
        Some(path) if exists(&path) => ComServer::Other(path),
        Some(path) => ComServer::Gone(path),
    })
}

/// Deletes the per-user registration of Arke's COM class and writes it again for `exe`, with
/// its backup entry. Deleting the key, not only writing the value, is what makes COM read it
/// again: once COM failed to start an exe that was gone, it keeps answering "Class not
/// registered" for the class, even after the value names an exe that is there, until the key
/// is created anew (ARM 12-04, #750, #793). Deleting first also drops a value of another type;
/// the backup never takes the old value for one to put back.
///
/// # Errors
/// As [`apply`].
pub fn repair_com_class(
    reg: &dyn Registry,
    store: &dyn BackupStore,
    exe: &Path,
) -> Result<Applied, Error> {
    let key = com_class_key();
    check_allowed(&key)?;
    reg.delete_value(&key, "")?;
    reg.delete_key_if_empty(&key)?;
    register_com_class(reg, store, exe)
}

/// Saves what is there before each of `specs` to the backup (before the first write), then writes
/// whatever differs.
fn apply_specs(
    reg: &dyn Registry,
    store: &dyn BackupStore,
    specs: &[Spec],
) -> Result<Applied, Error> {
    for spec in specs {
        check_allowed(&spec.key)?;
    }
    let mut backup = store.load()?.unwrap_or_else(|| Backup {
        version: 1,
        ..Backup::default()
    });
    let mut dirty = false;
    for spec in specs {
        let current = reg.read(&spec.key, spec.value)?;
        // Another program's that already says the same: not Arke's to remove later.
        if spec.stock
            && current.as_ref() == Some(&spec.data())
            && !backup
                .entries
                .iter()
                .any(|e| e.key == spec.key && e.value == spec.value)
        {
            continue;
        }
        // What to put back later: whatever is there that Arke didn't write.
        let foreign = current.filter(|v| !spec.pattern.matches(v));
        let known = backup
            .entries
            .iter_mut()
            .find(|e| e.key == spec.key && e.value == spec.value);
        if let Some(entry) = known {
            if foreign.is_some() && entry.prior != foreign {
                // Changed by someone else since: that is the original now.
                entry.prior = foreign;
                dirty = true;
            }
            if entry.ours != spec.pattern {
                entry.ours = spec.pattern.clone();
                dirty = true;
            }
        } else {
            backup.entries.push(BackupEntry {
                key: spec.key.clone(),
                value: spec.value.to_owned(),
                ours: spec.pattern.clone(),
                prior: foreign,
            });
            dirty = true;
        }
        for key in chain(&spec.key) {
            if !backup.created_keys.contains(&key) && !reg.key_exists(&key)? {
                backup.created_keys.push(key);
                dirty = true;
            }
        }
    }
    if dirty {
        store.save(&backup)?;
    }
    let mut applied = Applied::default();
    for spec in specs {
        let desired = spec.data();
        let current = reg.read(&spec.key, spec.value)?;
        if current.as_ref() == Some(&desired) {
            continue;
        }
        // Another Arke's command (the exe moved): repaired rather than taken over.
        if matches!(spec.pattern, Pattern::Command(_))
            && current.as_ref().is_some_and(|v| spec.pattern.matches(v))
        {
            applied.repaired += 1;
        }
        reg.write(&spec.key, spec.value, &desired)?;
        applied.written += 1;
    }
    Ok(applied)
}

/// Puts back the Win+E values Arke wrote and forgets them in the backup; the folder verbs stay.
fn drop_win_e(reg: &dyn Registry, store: &dyn BackupStore) -> Result<usize, Error> {
    let Some(mut backup) = store.load()? else {
        return Ok(0);
    };
    let class = classes_key(&format!(r"CLSID\{WIN_E_CLSID}"));
    let under = |key: &str| {
        key.get(..class.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(&class))
    };
    let (mut win_e, rest): (Vec<BackupEntry>, Vec<BackupEntry>) =
        backup.entries.drain(..).partition(|e| under(&e.key));
    in_put_back_order(&mut win_e);
    if win_e.is_empty() {
        backup.entries = rest;
        return Ok(0);
    }
    let mut done = 0;
    for entry in &win_e {
        check_allowed(&entry.key)?;
        if put_back(reg, entry)? == PutBack::Changed {
            done += 1;
        }
    }
    let (mut drop_keys, keep_keys): (Vec<String>, Vec<String>) =
        backup.created_keys.drain(..).partition(|k| under(k));
    drop_keys.extend(win_e.iter().flat_map(|e| managed_chain(&e.key)));
    delete_empty(reg, drop_keys)?;
    backup.entries = rest;
    backup.created_keys = keep_keys;
    store.save(&backup)?;
    Ok(done)
}

/// What [`put_back`] did with one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PutBack {
    /// Written back or removed.
    Changed,
    /// Already as it was.
    Same,
    /// Somebody else changed it after Arke: left alone.
    LeftAlone,
}

/// Puts one value back as it was before Arke, unless somebody else changed it since.
fn put_back(reg: &dyn Registry, entry: &BackupEntry) -> Result<PutBack, Error> {
    let current = reg.read(&entry.key, &entry.value)?;
    if !current.as_ref().is_none_or(|v| entry.ours.matches(v)) {
        return Ok(PutBack::LeftAlone);
    }
    // A backup from an older build may hold another Arke's command as the value before Arke:
    // that is Arke's too, so it goes away instead of coming back.
    let prior = entry.prior.as_ref().filter(|p| !entry.ours.matches(p));
    match (prior, current) {
        (Some(prior), current) if current.as_ref() != Some(prior) => {
            reg.write(&entry.key, &entry.value, prior)?;
            Ok(PutBack::Changed)
        }
        (None, Some(_)) => {
            reg.delete_value(&entry.key, &entry.value)?;
            Ok(PutBack::Changed)
        }
        _ => Ok(PutBack::Same),
    }
}

/// Puts everything back as it was before [`apply`] and removes the backup. Values somebody else
/// changed after Arke are left alone. Without a backup, only Arke's own values are removed. Also
/// mends a home verb that was left without a command ([`keep_home_verbs`]).
///
/// # Errors
/// A registry or backup call failed; the backup is kept so it can be retried.
pub fn restore(reg: &dyn Registry, store: &dyn BackupStore) -> Result<Restored, Error> {
    let mut done = Restored::default();
    let backup = store.load()?;
    done.had_backup = backup.is_some();
    let (mut entries, created) = if let Some(b) = backup {
        (b.entries, b.created_keys)
    } else {
        // No record of the originals: assume there were none.
        let entries: Vec<BackupEntry> = specs(Path::new("arke.exe"), true, VerbMode::Command)
            .into_iter()
            .map(|s| BackupEntry {
                key: s.key,
                value: s.value.to_owned(),
                ours: s.pattern,
                prior: None,
            })
            .collect();
        let created = entries.iter().flat_map(|e| chain(&e.key)).collect();
        (entries, created)
    };
    in_put_back_order(&mut entries);
    for entry in &entries {
        check_allowed(&entry.key)?;
        match put_back(reg, entry)? {
            PutBack::Changed => done.values += 1,
            PutBack::LeftAlone => done.left_alone += 1,
            PutBack::Same => {}
        }
    }
    let mut keys: Vec<String> = created;
    keys.extend(entries.iter().flat_map(|e| managed_chain(&e.key)));
    delete_empty(reg, keys)?;
    done.kept = keep_home_verbs(reg)?;
    store.remove()?;
    Ok(done)
}

/// Gives the verbs of [`HOME_CLSIDS`] that are still there, but have nothing to run, what Windows
/// has under `Folder` ([`home_specs`]); returns how many.
///
/// A program that hides menu entries writes a value of its own (`ProgrammaticAccessOnly`) in the
/// verb's key, which so outlives Arke's values. Windows has no such verb there itself, so without
/// a command Win+E and the taskbar's icon opened an error instead of File Explorer (#2539; on
/// 19045, Windows 11 opens it all the same). The value stays, whoever wrote it, and so does a verb
/// that runs something. The same left under `Folder` or the Win+E class does no harm: Windows' own
/// command shows through it.
fn keep_home_verbs(reg: &dyn Registry) -> Result<usize, Error> {
    let says = |key: &str, value: &str| -> Result<bool, Error> {
        let value = reg.read(key, value)?;
        Ok(value.is_some_and(|v| v.as_sz().is_none_or(|text| !text.is_empty())))
    };
    let mut kept = 0;
    for clsid in HOME_CLSIDS {
        let verb = home_key(clsid);
        if !reg.key_exists(&verb)?
            || says(&format!(r"{verb}\command"), "")?
            || says(&format!(r"{verb}\command"), "DelegateExecute")?
            || says(&format!(r"{verb}\DropTarget"), "CLSID")?
            || says(&verb, "ExplorerCommandHandler")?
        {
            continue;
        }
        for spec in home_specs(clsid) {
            check_allowed(&spec.key)?;
            // An empty `DelegateExecute` is as good as none here.
            if reg.read(&spec.key, spec.value)?.is_none() || spec.value == "DelegateExecute" {
                reg.write(&spec.key, spec.value, &spec.data())?;
            }
        }
        kept += 1;
    }
    Ok(kept)
}

/// The keys of a value Arke manages that may go once empty: from the value's key up to, but not
/// including, `Folder` or the class id's parent `CLSID`. Needed because an empty key under
/// `HKCU\Software\Classes` hides the one Windows ships (an empty Win+E `command` key leaves
/// Win+E doing nothing), and a backup from an older build may not list the keys Arke created.
fn managed_chain(key: &str) -> Vec<String> {
    chain(key)
        .into_iter()
        .filter(|k| k.matches('\\').count() > CLASSES.matches('\\').count() + 1)
        .filter(|k| !k.eq_ignore_ascii_case(&classes_key("CLSID")))
        .collect()
}

/// Deletes each key that holds nothing, deepest first; a key that still holds anything stays.
fn delete_empty(reg: &dyn Registry, mut keys: Vec<String>) -> Result<(), Error> {
    keys.sort_by_key(|k| std::cmp::Reverse(k.matches('\\').count()));
    keys.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    for key in &keys {
        check_allowed(key)?;
        reg.delete_key_if_empty(key)?;
    }
    Ok(())
}

/// Whether any folder verb or Win+E is registered to start `exe`. Removing one copy of Arke hands
/// folders back only when they are this copy's: another copy keeps what it registered.
pub fn handled_by(reg: &dyn Registry, exe: &Path) -> bool {
    command_exes(reg).any(|path| same_exe(&path, exe))
}

/// The exes the folder verbs' and Win+E's commands start, where Arke wrote them.
fn command_exes(reg: &dyn Registry) -> impl Iterator<Item = PathBuf> + '_ {
    FOLDER_VERBS
        .iter()
        .map(|(verb, _)| verb_key(verb))
        .chain(std::iter::once(classes_key(&format!(
            r"CLSID\{WIN_E_CLSID}\shell\opennewwindow\command"
        ))))
        .filter_map(|key| reg.read(&key, "").ok().flatten().and_then(|v| v.as_sz()))
        .filter_map(|command| registered_exe(&command))
}

/// What a copy of Arke that never registers (a portable one) finds of a registration another run
/// left, which nothing would ever undo: an Arke exe named by a folder verb, Win+E or Arke's COM
/// class that is gone (moved or deleted: then no folder opens at all), or that is `exe` itself
/// (registered before it became portable, and it doesn't answer as the folder handler now).
/// Another copy of Arke that is still there keeps its registration, and another program's values
/// are never Arke's. `exists` is asked about each exe named. Only reads.
pub fn leftover(reg: &dyn Registry, exe: &Path, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let server = reg
        .read(&com_class_key(), "")
        .ok()
        .flatten()
        .and_then(|value| value.as_sz())
        .and_then(|text| command_exe(&text, ""));
    command_exes(reg)
        .chain(server)
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| is_arke_exe(&name.to_string_lossy()))
        })
        .find(|path| same_exe(path, exe) || !exists(path))
}

/// Whether the folder verbs call Arke over COM now (`DelegateExecute` is Arke's class id).
pub fn uses_com(reg: &dyn Registry) -> bool {
    let key = verb_key(FOLDER_VERBS[0].0);
    reg.read(&key, "DelegateExecute")
        .ok()
        .flatten()
        .and_then(|v| v.as_sz())
        .is_some_and(|id| id.eq_ignore_ascii_case(ARKE_CLSID))
}

/// The same exe: the same path without case, or the same file through a link. Scoop registers
/// `apps\arke\current\arke.exe` (a junction) but runs a manifest's uninstall script from the
/// version folder (`apps\arke\0.8.0\arke.exe`), so "Remove Arke" didn't see the registration as
/// its own and left folders pointing at the deleted exe.
fn same_exe(a: &Path, b: &Path) -> bool {
    let text = |p: &Path| p.as_os_str().to_string_lossy().to_lowercase();
    text(a) == text(b)
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if text(&a) == text(&b)
        )
}

/// Who handles each command Arke can register, one line each, for problem reports: Win+E and the
/// folder verbs, whether the command is this exe's, another Arke's or another program's, and whether
/// `DelegateExecute` is empty (otherwise the shell's own handler wins over the command). Only reads.
/// Gives exe file names, never paths.
pub fn describe(reg: &dyn Registry, exe: &Path) -> Vec<String> {
    let read = |key: &str, value: &str| reg.read(key, value).ok().flatten().and_then(|v| v.as_sz());
    let mut keys: Vec<(String, String)> = FOLDER_VERBS
        .iter()
        .map(|(verb, _)| (format!("folder {verb}"), verb_key(verb)))
        .collect();
    keys.push((
        "Win+E".into(),
        classes_key(&format!(r"CLSID\{WIN_E_CLSID}\shell\opennewwindow\command")),
    ));
    keys.into_iter()
        .map(|(label, key)| {
            let command = read(&key, "");
            let who = match (
                command.as_deref(),
                command.as_deref().and_then(registered_exe),
            ) {
                (None, _) => "not set (File Explorer)".to_string(),
                (_, Some(path)) if path == exe => "this Arke".to_string(),
                (_, Some(path)) => format!(
                    "another exe ({})",
                    path.file_name()
                        .map_or_default(|n| n.to_string_lossy().into_owned())
                ),
                (Some(_), None) => "another program".to_string(),
            };
            let delegate = match read(&key, "DelegateExecute").as_deref() {
                None => "no DelegateExecute",
                Some("") => "DelegateExecute empty",
                Some(id) if id.eq_ignore_ascii_case(ARKE_CLSID) => {
                    "DelegateExecute Arke's COM class"
                }
                Some(_) => "DelegateExecute set (the shell's own handler runs)",
            };
            format!("- {label}: {who}, {delegate}")
        })
        .chain(std::iter::once({
            let server = read(
                &classes_key(&format!(r"CLSID\{ARKE_CLSID}\LocalServer32")),
                "",
            );
            let who = match server.as_deref().and_then(|text| command_exe(text, "")) {
                None if server.is_none() => "not registered".to_string(),
                None => "another program".to_string(),
                Some(path) if path == exe => "this Arke".to_string(),
                Some(path) => format!(
                    "another exe ({})",
                    path.file_name()
                        .map_or_default(|n| n.to_string_lossy().into_owned())
                ),
            };
            format!("- COM class: {who}")
        }))
        .collect()
}

/// Classes whose `open` verb Windows asks before `Folder`'s when a folder or a drive is opened.
const OPEN_CLASSES: [&str; 2] = ["Directory", "Drive"];

/// The text of a string value, `REG_EXPAND_SZ` too (a command often is one).
fn command_text(reg: &dyn Registry, key: &str, value: &str) -> Option<String> {
    let value = reg.read(key, value).ok().flatten()?;
    RegValue {
        kind: REG_SZ,
        ..value
    }
    .as_sz()
}

/// The exe path a command line starts with: the quoted part, or up to the first `.exe`.
fn command_path(text: &str) -> Option<&str> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"') {
        return rest.split_once('"').map(|(path, _)| path);
    }
    let lower = text.to_ascii_lowercase();
    let end = lower
        .find(".exe")
        .map(|at| at + 4)
        .or_else(|| text.find(' '))
        .unwrap_or(text.len());
    Some(&text[..end]).filter(|path| !path.is_empty())
}

/// What the `open` verbs of `Directory` and `Drive` say, per hive, for problem reports: Windows asks
/// them before `Folder`'s, so a program that left one pointing at an exe that is gone makes
/// "Open" on a folder fail with "application not found" (0x800401F5) whatever `Folder` says (#1646).
/// One line each: whether it is set, the exe's file name (never the path), whether that file
/// exists (`exists` gets the path as stored, with `%VARIABLES%`), and `DelegateExecute`; then one
/// line telling whether that is what makes it fail. Only reads.
pub fn describe_open_commands(
    user: &dyn Registry,
    machine: &dyn Registry,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut failing = None;
    for class in OPEN_CLASSES {
        let key = classes_key(&format!(r"{class}\shell\open\command"));
        for (hive, reg) in [("HKCU", user), ("HKLM", machine)] {
            let command = command_text(reg, &key, "");
            let delegate = command_text(reg, &key, "DelegateExecute");
            let delegate_text = match delegate.as_deref() {
                None => "no DelegateExecute",
                Some("") => "DelegateExecute empty",
                Some(id) if id.eq_ignore_ascii_case(ARKE_CLSID) => {
                    "DelegateExecute Arke's COM class"
                }
                Some(_) => "DelegateExecute set",
            };
            let Some(command) = command else {
                lines.push(if delegate.is_some() {
                    format!("- {class} open ({hive}): no command, {delegate_text}")
                } else {
                    format!("- {class} open ({hive}): not set")
                });
                continue;
            };
            let Some(path) = command_path(&command) else {
                lines.push(format!("- {class} open ({hive}): no exe, {delegate_text}"));
                continue;
            };
            let name = path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or_default()
                .to_owned();
            let there = exists(path);
            lines.push(format!(
                "- {class} open ({hive}): {name} ({}), {delegate_text}",
                if there { "found" } else { "missing" }
            ));
            // With a `DelegateExecute` the shell doesn't run the command line at all.
            if !there && delegate.as_deref().is_none_or(str::is_empty) && failing.is_none() {
                failing = Some(format!("{class} {hive} names {name}"));
            }
        }
    }
    lines.push(match failing {
        Some(who) => format!(
            "- Opening a folder with \"Open\" fails with 0x800401F5 (application not found): {who}, which is missing"
        ),
        None => "- No Directory or Drive open command names a missing exe (a failure through Arke's COM class is \"class not registered\" or \"server execution failed\", not 0x800401F5)".to_owned(),
    });
    lines
}

/// A [`Registry`] in memory, for tests.
#[derive(Default)]
pub struct MemoryRegistry {
    /// Key (lower case) to its values (names lower case).
    state: Mutex<BTreeMap<String, BTreeMap<String, RegValue>>>,
    /// Number of `write` calls.
    writes: Mutex<usize>,
}

impl MemoryRegistry {
    /// Number of writes so far.
    #[must_use]
    pub fn writes(&self) -> usize {
        *self.writes.lock()
    }

    /// Sets a string value directly (test setup; creates parent keys).
    pub fn put(&self, key: &str, value: &str, text: &str) {
        self.insert(key, value, RegValue::sz(text));
    }

    /// Sets a raw value directly (test setup; creates parent keys).
    pub fn put_raw(&self, key: &str, value: &str, data: RegValue) {
        self.insert(key, value, data);
    }

    /// Creates an empty key and its parents.
    pub fn make_key(&self, key: &str) {
        let mut state = self.state.lock();
        for k in chain(key) {
            state.entry(k.to_lowercase()).or_default();
        }
    }

    /// The text of a string value.
    #[must_use]
    pub fn text(&self, key: &str, value: &str) -> Option<String> {
        self.read(key, value).ok().flatten().and_then(|v| v.as_sz())
    }

    /// Every key and value as `(key, name, text)`, sorted, for comparing whole states. A key shows
    /// up as `(key, "<key>", "")`.
    #[must_use]
    pub fn snapshot(&self) -> Vec<(String, String, String)> {
        let state = self.state.lock();
        let mut out = Vec::new();
        for (key, values) in state.iter() {
            out.push((key.clone(), "<key>".into(), String::new()));
            for (name, v) in values {
                out.push((
                    key.clone(),
                    name.clone(),
                    v.as_sz().unwrap_or_else(|| format!("{:?}", v.data)),
                ));
            }
        }
        drop(state);
        out
    }

    fn insert(&self, key: &str, value: &str, data: RegValue) {
        let mut state = self.state.lock();
        for k in chain(key) {
            state.entry(k.to_lowercase()).or_default();
        }
        state
            .entry(key.to_lowercase())
            .or_default()
            .insert(value.to_lowercase(), data);
    }
}

impl Registry for MemoryRegistry {
    fn read(&self, key: &str, value: &str) -> Result<Option<RegValue>, Error> {
        Ok(self
            .state
            .lock()
            .get(&key.to_lowercase())
            .and_then(|v| v.get(&value.to_lowercase()))
            .cloned())
    }

    fn key_exists(&self, key: &str) -> Result<bool, Error> {
        Ok(self.state.lock().contains_key(&key.to_lowercase()))
    }

    fn write(&self, key: &str, value: &str, data: &RegValue) -> Result<(), Error> {
        *self.writes.lock() += 1;
        self.insert(key, value, data.clone());
        Ok(())
    }

    fn delete_value(&self, key: &str, value: &str) -> Result<(), Error> {
        if let Some(values) = self.state.lock().get_mut(&key.to_lowercase()) {
            values.remove(&value.to_lowercase());
        }
        Ok(())
    }

    fn delete_key_if_empty(&self, key: &str) -> Result<bool, Error> {
        let mut state = self.state.lock();
        let lower = key.to_lowercase();
        let Some(values) = state.get(&lower) else {
            return Ok(true);
        };
        let child = format!("{lower}\\");
        if !values.is_empty() || state.keys().any(|k| k.starts_with(&child)) {
            return Ok(false);
        }
        state.remove(&lower);
        drop(state);
        Ok(true)
    }
}

/// A [`BackupStore`] in memory, for tests.
#[derive(Default)]
pub struct MemoryBackup(pub Mutex<Option<Backup>>);

impl BackupStore for MemoryBackup {
    fn load(&self) -> Result<Option<Backup>, Error> {
        Ok(self.0.lock().clone())
    }

    fn save(&self, backup: &Backup) -> Result<(), Error> {
        *self.0.lock() = Some(backup.clone());
        Ok(())
    }

    fn remove(&self) -> Result<(), Error> {
        *self.0.lock() = None;
        Ok(())
    }
}

/// The backup as a JSON file.
pub struct FileBackup(pub PathBuf);

impl BackupStore for FileBackup {
    fn load(&self) -> Result<Option<Backup>, Error> {
        let bytes = match std::fs::read(&self.0) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(Error::Backup(err.to_string())),
        };
        if let Ok(backup) = serde_json::from_slice::<Backup>(&bytes) {
            return Ok(Some(backup));
        }
        // Unreadable: keep it for the user and carry on as if there were none.
        let aside = self.0.with_extension("json.bad");
        log::warn!(
            "unreadable folder handler backup, moved to {}",
            aside.display()
        );
        let _ = std::fs::rename(&self.0, aside);
        Ok(None)
    }

    fn save(&self, backup: &Backup) -> Result<(), Error> {
        let io = |e: std::io::Error| Error::Backup(e.to_string());
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let json = serde_json::to_vec_pretty(backup).map_err(|e| Error::Backup(e.to_string()))?;
        let tmp = self.0.with_extension("json.tmp");
        crate::fs::replace_file(&self.0, &tmp, json).map_err(io)
    }

    fn remove(&self) -> Result<(), Error> {
        match std::fs::remove_file(&self.0) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::Backup(err.to_string()))
            }
            _ => Ok(()),
        }
    }
}

// Registry keys, `C:\` commands and junctions: only Windows has what these tests describe.
#[cfg(all(test, windows))]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Apps\Arke\arke.exe";
    const OPEN_CMD: &str = r"Software\Classes\Folder\shell\open\command";
    const EXPLORE_CMD: &str = r"Software\Classes\Folder\shell\explore\command";
    const NEW_WINDOW_CMD: &str = r"Software\Classes\Folder\shell\opennewwindow\command";
    const THIS_PC: &str =
        r"Software\Classes\CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}\shell\opennewwindow";
    const WIN_E_CMD: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";
    const STOCK_DELEGATE: &str = "{11dbb47c-a525-400b-9e80-a54615a090c0}";
    const COM_SERVER: &str =
        r"Software\Classes\CLSID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\LocalServer32";

    fn exe() -> &'static Path {
        Path::new(EXE)
    }

    /// The installer hands folders back without the program, so it has its own list: every verb
    /// and place written here is in it.
    #[test]
    fn the_installer_hands_back_every_verb() {
        let script = include_str!("../../../installer/arke.iss");
        let (_, hands_back) = script.split_once("procedure HandFoldersBack;").unwrap();
        let (hands_back, _) = hands_back.split_once("\nend;").unwrap();
        for (verb, _) in FOLDER_VERBS {
            let key = format!(r"'Software\Classes\Folder\shell\{verb}'");
            assert!(hands_back.contains(&key), "{verb}");
        }
        for clsid in HOME_CLSIDS {
            let call = format!("HandBackHome('{clsid}');");
            assert!(hands_back.contains(&call), "{clsid}");
        }
        assert!(hands_back.contains(WIN_E_CLSID));
        assert!(script.contains(STOCK_CLSID), "what HandBackHome looks for");
    }

    /// Problem reports say who handles Win+E and the folder verbs, by exe name only.
    #[test]
    fn describes_who_handles_each_command() {
        let reg = MemoryRegistry::default();
        assert_eq!(
            describe(&reg, exe()),
            [
                "- folder open: not set (File Explorer), no DelegateExecute",
                "- folder explore: not set (File Explorer), no DelegateExecute",
                "- folder opennewwindow: not set (File Explorer), no DelegateExecute",
                "- Win+E: not set (File Explorer), no DelegateExecute",
                "- COM class: not registered",
            ]
        );
        reg.put(OPEN_CMD, "", &format!(r#""{EXE}" "%1""#));
        reg.put(OPEN_CMD, "DelegateExecute", "");
        reg.put(
            EXPLORE_CMD,
            "",
            r#""C:\Users\me\Downloads\arke-0.2.0.exe" "%1""#,
        );
        reg.put(EXPLORE_CMD, "DelegateExecute", STOCK_DELEGATE);
        reg.put(NEW_WINDOW_CMD, "", &format!(r#""{EXE}" --new-window "%1""#));
        reg.put(NEW_WINDOW_CMD, "DelegateExecute", ARKE_CLSID);
        reg.put(WIN_E_CMD, "", r#""C:\Files\Files.App.Launcher.exe""#);
        reg.put(WIN_E_CMD, "DelegateExecute", "");
        reg.put(COM_SERVER, "", &format!(r#""{EXE}""#));
        assert_eq!(
            describe(&reg, exe()),
            [
                "- folder open: this Arke, DelegateExecute empty",
                "- folder explore: another exe (arke-0.2.0.exe), DelegateExecute set (the shell's own handler runs)",
                "- folder opennewwindow: this Arke, DelegateExecute Arke's COM class",
                "- Win+E: another program, DelegateExecute empty",
                "- COM class: this Arke",
            ]
        );
    }

    /// The `Directory` and `Drive` open commands are told per hive by exe name, with whether the
    /// file is there, and one line says whether a missing one is what makes "Open" fail (#1646).
    #[test]
    fn describes_the_directory_and_drive_open_commands() {
        const DIR_OPEN: &str = r"Software\Classes\Directory\shell\open\command";
        let user = MemoryRegistry::default();
        let machine = MemoryRegistry::default();
        let there = |path: &str| path.ends_with("here.exe");
        let lines = describe_open_commands(&user, &machine, &there);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "- Directory open (HKCU): not set");
        assert!(lines[4].contains("No Directory or Drive open command names a missing exe"));

        user.put(DIR_OPEN, "", r#""C:\Gone\private\other.exe" "%1""#);
        machine.put(DIR_OPEN, "", r#"%SystemRoot%\here.exe "%1""#);
        machine.put(DIR_OPEN, "DelegateExecute", "");
        let lines = describe_open_commands(&user, &machine, &there);
        assert_eq!(
            lines[..2],
            [
                "- Directory open (HKCU): other.exe (missing), no DelegateExecute",
                "- Directory open (HKLM): here.exe (found), DelegateExecute empty",
            ]
        );
        assert_eq!(
            lines[4],
            "- Opening a folder with \"Open\" fails with 0x800401F5 (application not found): Directory HKCU names other.exe, which is missing"
        );
        assert!(lines.iter().all(|l| !l.contains("private")), "no path");

        // With a `DelegateExecute` the command line isn't run, so it isn't the cause.
        user.put(DIR_OPEN, "DelegateExecute", ARKE_CLSID);
        let lines = describe_open_commands(&user, &machine, &there);
        assert!(lines[4].contains("No Directory or Drive open command"));
    }

    /// What the COM class starts is told with one read (for the startup log): this exe, another
    /// copy that is still there, nothing, an exe that is gone, or a value Arke doesn't write
    /// (#750, #793). Whether a file exists is only asked about another exe.
    #[test]
    fn tells_what_the_com_registration_starts() {
        let reg = MemoryRegistry::default();
        let asked = Mutex::new(Vec::new());
        let exists = |present: bool| {
            let asked = &asked;
            move |path: &Path| {
                asked.lock().push(path.to_path_buf());
                present
            }
        };
        let check = |present: bool| com_server(&reg, exe(), &exists(present)).unwrap();

        assert_eq!(check(true), ComServer::Missing);
        reg.put(COM_SERVER, "", &format!(r#""{}""#, EXE.to_uppercase()));
        assert_eq!(check(false), ComServer::This);
        assert!(asked.lock().is_empty(), "this exe needs no file check");

        let other = r"D:\Tools\arke-0.11.0.exe";
        reg.put(COM_SERVER, "", &format!(r#""{other}""#));
        assert_eq!(check(true), ComServer::Other(PathBuf::from(other)));
        assert_eq!(check(false), ComServer::Gone(PathBuf::from(other)));

        for broken in [
            RegValue::sz(EXE),
            RegValue::sz(r#""C:\Apps\Other\other.exe""#),
            RegValue {
                kind: 2,
                ..RegValue::sz(&format!(r#""{EXE}""#))
            },
        ] {
            reg.put_raw(COM_SERVER, "", broken);
            assert_eq!(check(true), ComServer::Broken);
        }
    }

    /// The repair deletes the broken value and writes the class again for this exe; the backup
    /// doesn't keep the broken value as the one to put back, so turning off still leaves nothing.
    #[test]
    fn repairs_a_broken_com_registration_without_backing_it_up() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, Path::new(r"D:\Gone\arke.exe")).unwrap();
        reg.put_raw(
            COM_SERVER,
            "",
            RegValue {
                kind: 2,
                ..RegValue::sz(r"%LOCALAPPDATA%\Gone\arke.exe")
            },
        );
        reg.put(COM_SERVER, "Leftover", "x");

        let done = repair_com_class(&reg, &backup, exe()).unwrap();
        assert_eq!(done.written, 1);
        assert_eq!(reg.text(COM_SERVER, "").unwrap(), format!(r#""{EXE}""#));
        let entry = backup
            .load()
            .unwrap()
            .unwrap()
            .entries
            .into_iter()
            .find(|e| e.key == COM_SERVER)
            .unwrap();
        assert_eq!(entry.prior, None, "the broken value is not one to put back");

        reg.delete_value(COM_SERVER, "Leftover").unwrap();
        restore(&reg, &backup).unwrap();
        assert!(reg.snapshot().is_empty(), "{:?}", reg.snapshot());
    }

    /// A portable copy finds what another run left: an Arke exe that is gone, or itself; never
    /// another copy that is still there, nor another program.
    #[test]
    fn finds_a_registration_left_for_an_exe_that_is_gone() {
        let portable = Path::new(r"D:\Arke\arke.exe");
        let gone = Path::new(r"C:\Users\me\Desktop\arke.exe");
        let installed = Path::new(r"C:\Program Files\Arke\arke.exe");
        let exists = |path: &Path| path != gone;
        let reg = MemoryRegistry::default();
        assert_eq!(
            leftover(&reg, portable, &exists),
            None,
            "nothing registered"
        );

        reg.put(OPEN_CMD, "", &cmd(r"D:\Other\fm.exe"));
        reg.put(COM_SERVER, "", r#""D:\Other\fm.exe""#);
        assert_eq!(
            leftover(&reg, portable, &|_| false),
            None,
            "another program's"
        );

        let reg = MemoryRegistry::default();
        apply(&reg, &MemoryBackup::default(), installed).unwrap();
        assert_eq!(
            leftover(&reg, portable, &exists),
            None,
            "a copy that is there"
        );

        let reg = MemoryRegistry::default();
        apply(&reg, &MemoryBackup::default(), gone).unwrap();
        assert_eq!(leftover(&reg, portable, &exists), Some(gone.to_path_buf()));

        let reg = MemoryRegistry::default();
        apply(&reg, &MemoryBackup::default(), portable).unwrap();
        assert_eq!(
            leftover(&reg, portable, &|_| true),
            Some(portable.to_path_buf()),
            "registered before it became portable"
        );

        // Only the COM class is left.
        let reg = MemoryRegistry::default();
        register_com_class(&reg, &MemoryBackup::default(), gone).unwrap();
        assert_eq!(leftover(&reg, portable, &exists), Some(gone.to_path_buf()));
    }

    #[test]
    fn knows_whose_folder_handler_it_is() {
        let reg = MemoryRegistry::default();
        assert!(!handled_by(&reg, exe()));
        // Another copy of Arke registered itself.
        reg.put(OPEN_CMD, "", r#""C:\Users\me\Tools\arke.exe" "%1""#);
        assert!(!handled_by(&reg, exe()));
        // Win+E alone is enough, and case doesn't matter.
        reg.put(WIN_E_CMD, "", &format!("\"{}\" --home", EXE.to_uppercase()));
        assert!(handled_by(&reg, exe()));
    }

    /// Scoop registers through its `current` junction and runs the uninstall from the version
    /// folder: the same exe, so "Remove Arke" hands folders back to File Explorer.
    #[test]
    fn a_registration_through_a_junction_is_this_exe() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let base = tmp_dir.path().to_path_buf();
        let version = base.join("0.8.0");
        std::fs::create_dir_all(&version).unwrap();
        std::fs::write(version.join("arke.exe"), b"x").unwrap();
        let current = base.join("current");
        let linked = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&current)
            .arg(&version)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(linked, "junction");
        let reg = MemoryRegistry::default();
        reg.put(
            OPEN_CMD,
            "",
            &cmd(&current.join("arke.exe").display().to_string()),
        );
        let mine = handled_by(&reg, &version.join("arke.exe"));
        let other = handled_by(&reg, &base.join("other").join("arke.exe"));
        let _ = std::fs::remove_dir(&current);
        assert!(mine);
        assert!(!other);
    }

    fn cmd(exe: &str) -> String {
        format!(r#""{exe}" "%1""#)
    }

    #[test]
    fn writes_the_folder_verbs_and_win_e_and_nothing_else() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        let applied = apply(&reg, &backup, exe()).unwrap();
        assert_eq!(
            applied,
            Applied {
                written: 21,
                repaired: 0,
                dropped: 0
            }
        );
        for key in [OPEN_CMD, EXPLORE_CMD] {
            assert_eq!(reg.text(key, "").unwrap(), cmd(EXE));
            assert_eq!(reg.text(key, "DelegateExecute").as_deref(), Some(""));
        }
        // "Open in new window" asks for a window of its own (#1528); the places Win+E opens keep
        // Windows' own, flag and all.
        assert_eq!(
            reg.text(NEW_WINDOW_CMD, "").as_deref(),
            Some(r#""C:\Apps\Arke\arke.exe" --new-window "%1""#)
        );
        assert_eq!(
            reg.text(NEW_WINDOW_CMD, "DelegateExecute").as_deref(),
            Some("")
        );
        let this_pc = format!(r"{THIS_PC}\command");
        assert_eq!(
            reg.text(&this_pc, "DelegateExecute").as_deref(),
            Some(STOCK_DELEGATE)
        );
        assert_eq!(reg.read(&this_pc, "").unwrap(), None);
        assert_eq!(
            reg.read(THIS_PC, "LaunchExplorerFlags").unwrap(),
            Some(RegValue::dword(1))
        );
        assert_eq!(
            reg.text(WIN_E_CMD, "").as_deref(),
            Some(r#""C:\Apps\Arke\arke.exe" --home"#)
        );
        assert_eq!(reg.text(WIN_E_CMD, "DelegateExecute").as_deref(), Some(""));
        for (key, _, _) in reg.snapshot() {
            // Nothing of Directory and Drive, whose "open" comes before Folder's (#1646).
            let allowed = [
                r"software\classes\folder\shell\",
                r"software\classes\clsid\",
            ];
            // The keys on the way to them are listed too.
            let ok = |a: &&str| key.starts_with(*a) || a.starts_with(key.as_str());
            assert!(allowed.iter().any(ok), "{key}");
        }
    }

    #[test]
    fn win_e_is_left_to_file_explorer_unless_asked_for() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        // Someone had their own Win+E command before Arke.
        reg.put(WIN_E_CMD, "", r#""D:\Other\fm.exe""#);
        let applied = apply_scoped(&reg, &backup, exe(), false).unwrap();
        assert_eq!(
            applied.written, 19,
            "only the folder verbs, what keeps Win+E from them, and the COM class"
        );
        assert_eq!(
            reg.text(WIN_E_CMD, "").as_deref(),
            Some(r#""D:\Other\fm.exe""#)
        );
        assert_eq!(reg.text(WIN_E_CMD, "DelegateExecute"), None);

        // Turned on, then off again: the other program's Win+E is back, the folder verbs stay.
        apply_scoped(&reg, &backup, exe(), true).unwrap();
        assert_eq!(
            reg.text(WIN_E_CMD, "").as_deref(),
            Some(r#""C:\Apps\Arke\arke.exe" --home"#)
        );
        let off = apply_scoped(&reg, &backup, exe(), false).unwrap();
        assert_eq!(off.written, 0);
        assert_eq!(off.dropped, 2);
        assert_eq!(
            reg.text(WIN_E_CMD, "").as_deref(),
            Some(r#""D:\Other\fm.exe""#)
        );
        assert_eq!(reg.text(WIN_E_CMD, "DelegateExecute"), None);
        assert_eq!(reg.text(OPEN_CMD, "").unwrap(), cmd(EXE));

        // Turning "Open folders in Arke" off afterwards still puts everything back.
        restore(&reg, &backup).unwrap();
        assert_eq!(
            reg.text(WIN_E_CMD, "").as_deref(),
            Some(r#""D:\Other\fm.exe""#)
        );
        assert_eq!(reg.text(OPEN_CMD, ""), None);
    }

    #[test]
    fn win_e_keys_arke_created_are_removed_when_it_is_turned_off() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, exe()).unwrap();
        apply_scoped(&reg, &backup, exe(), false).unwrap();
        assert!(
            reg.snapshot()
                .iter()
                .all(|(key, _, _)| !key.contains("52205fd8")),
            "{:?}",
            reg.snapshot()
        );
        restore(&reg, &backup).unwrap();
        assert!(reg.snapshot().is_empty(), "{:?}", reg.snapshot());
    }

    #[test]
    fn release_file_names_count_as_arke() {
        for name in [
            "arke.exe",
            "Arke.exe",
            "arke-0.1.1.exe",
            "arke-0.1.1-arm64.exe",
            "arke-0.2.0-nightly.20261112.exe",
        ] {
            assert!(is_arke_exe(name), "{name}");
        }
        for name in [
            "fm.exe",
            "arke-indexd.exe",
            "arkeology.exe",
            "arke-0.1.1.txt",
        ] {
            assert!(!is_arke_exe(name), "{name}");
        }
    }

    #[test]
    fn a_release_exe_is_undone_completely() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        let release = Path::new(r"C:\Users\me\Downloads\arke-0.1.1.exe");
        apply(&reg, &backup, release).unwrap();
        let done = restore(&reg, &backup).unwrap();
        assert_eq!(done.left_alone, 0, "nothing mistaken for another program's");
        assert!(reg.snapshot().is_empty(), "{:?}", reg.snapshot());
    }

    #[test]
    fn an_older_arke_saved_as_the_previous_value_is_not_put_back() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        // What an older build left: its own command recorded as the value before Arke.
        let old = r#""D:\dist\arke-0.2.0-nightly.20261112.exe" "%1""#;
        backup
            .save(&Backup {
                version: 1,
                entries: vec![BackupEntry {
                    key: OPEN_CMD.into(),
                    value: String::new(),
                    ours: Pattern::Command(r#" "%1""#.into()),
                    prior: Some(RegValue::sz(old)),
                }],
                created_keys: Vec::new(),
            })
            .unwrap();
        reg.put(OPEN_CMD, "", &cmd(r"C:\Apps\arke-0.1.1.exe"));
        restore(&reg, &backup).unwrap();
        assert_eq!(
            reg.text(OPEN_CMD, ""),
            None,
            "neither Arke's command is left"
        );
    }

    #[test]
    fn keys_left_empty_are_removed_even_without_a_record_of_creating_them() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        // An older build created the keys; the backup it left only knows another Arke's values.
        let old_home = r#""D:\dist\arke-test.exe" --home"#;
        reg.put(WIN_E_CMD, "", old_home);
        reg.put(OPEN_CMD, "", &cmd(r"D:\dist\arke-test.exe"));
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        reg.put(
            r"Software\Classes\Folder\shell\open",
            "MultiSelectModel",
            "Document",
        );
        apply_scoped(&reg, &backup, exe(), true).unwrap();
        apply_scoped(&reg, &backup, exe(), false).unwrap();
        assert!(
            reg.snapshot()
                .iter()
                .all(|(key, _, _)| !key.contains("52205fd8")),
            "no empty Win+E key hides the one Windows ships: {:?}",
            reg.snapshot()
        );
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.text(OPEN_CMD, ""), None);
        assert_eq!(
            reg.text(OPEN_CMD, "DelegateExecute").as_deref(),
            Some(STOCK_DELEGATE),
            "the value from before Arke is back"
        );
        assert_eq!(
            reg.text(r"Software\Classes\Folder\shell\open", "MultiSelectModel")
                .as_deref(),
            Some("Document"),
            "other values and their keys stay"
        );
    }

    #[test]
    fn restore_after_a_clean_apply_leaves_no_trace() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, exe()).unwrap();
        assert!(backup.load().unwrap().is_some());
        let done = restore(&reg, &backup).unwrap();
        assert!(done.had_backup);
        assert_eq!(done.left_alone, 0);
        assert!(reg.snapshot().is_empty(), "{:?}", reg.snapshot());
        assert!(backup.load().unwrap().is_none(), "backup removed");
    }

    const THIS_PC_CMD: &str = r"Software\Classes\CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}\shell\opennewwindow\command";

    /// Another program's value in the key of a home verb, from before Arke or after, keeps the
    /// key there: the verb keeps Windows' own command, so Win+E opens File Explorer (#2539).
    #[test]
    fn a_home_verb_somebody_else_has_a_value_in_still_opens_file_explorer() {
        for before in [true, false] {
            let reg = MemoryRegistry::default();
            let backup = MemoryBackup::default();
            let hide = || reg.put(THIS_PC, "ProgrammaticAccessOnly", "");
            if before {
                hide();
            }
            apply(&reg, &backup, exe()).unwrap();
            hide();
            let done = restore(&reg, &backup).unwrap();
            assert_eq!(done.kept, 1, "before {before}");
            let left = reg.snapshot();
            assert!(
                left.iter()
                    .all(|(key, _, _)| THIS_PC_CMD.to_lowercase().starts_with(key.as_str())),
                "nothing else: {left:?}"
            );
            assert_eq!(
                reg.text(THIS_PC, "ProgrammaticAccessOnly").as_deref(),
                Some("")
            );
            assert_eq!(
                reg.text(THIS_PC_CMD, "DelegateExecute").as_deref(),
                Some(STOCK_DELEGATE)
            );
            assert_eq!(
                reg.read(THIS_PC, "LaunchExplorerFlags").unwrap(),
                Some(RegValue::dword(1))
            );
            // Again, and on and off again: the same.
            restore(&reg, &backup).unwrap();
            assert_eq!(reg.snapshot(), left);
            apply(&reg, &backup, exe()).unwrap();
            restore(&reg, &backup).unwrap();
            assert_eq!(reg.snapshot(), left);
        }
    }

    /// One an earlier Arke left without a command is mended without a backup to go by, as
    /// `arke --restore-explorer` runs.
    #[test]
    fn a_home_verb_left_without_a_command_is_mended() {
        let reg = MemoryRegistry::default();
        reg.put(THIS_PC, "ProgrammaticAccessOnly", "");
        reg.put(THIS_PC_CMD, "DelegateExecute", "");
        let done = restore(&reg, &MemoryBackup::default()).unwrap();
        assert_eq!((done.kept, done.had_backup), (1, false));
        assert_eq!(
            reg.text(THIS_PC_CMD, "DelegateExecute").as_deref(),
            Some(STOCK_DELEGATE)
        );
    }

    /// A home verb that runs another program's command, from before Arke or after, is that
    /// program's, whichever way it runs it.
    #[test]
    fn another_programs_home_verb_is_left_as_it_was() {
        let handler = r"Software\Classes\CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}\shell\opennewwindow\DropTarget";
        for (key, value) in [
            (THIS_PC_CMD, ""),
            (THIS_PC_CMD, "DelegateExecute"),
            (THIS_PC, "ExplorerCommandHandler"),
            (handler, "CLSID"),
        ] {
            let reg = MemoryRegistry::default();
            let backup = MemoryBackup::default();
            reg.put(key, value, "theirs");
            let theirs = reg.snapshot();
            apply(&reg, &backup, exe()).unwrap();
            assert_eq!(restore(&reg, &backup).unwrap().kept, 0, "{key} {value}");
            let has = |entry: &(String, String, String)| reg.snapshot().contains(entry);
            assert!(theirs.iter().all(has), "{key} {value}");

            let reg = MemoryRegistry::default();
            apply(&reg, &backup, exe()).unwrap();
            reg.put(key, value, "theirs");
            assert_eq!(restore(&reg, &backup).unwrap().kept, 0, "{key} {value}");
            assert_eq!(reg.text(key, value).as_deref(), Some("theirs"));
        }
    }

    #[test]
    fn restore_puts_back_what_another_file_manager_had_set() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        // Another file manager registered the same verbs (with a non-empty delegate on one).
        reg.put(OPEN_CMD, "", &cmd(r"D:\Other\fm.exe"));
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        reg.put(EXPLORE_CMD, "", &cmd(r"D:\Other\fm.exe"));
        reg.put(WIN_E_CMD, "", r#""D:\Other\fm.exe""#);
        reg.make_key(r"Software\Classes\Folder");
        let before = reg.snapshot();
        apply(&reg, &backup, exe()).unwrap();
        assert_ne!(reg.snapshot(), before);
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.snapshot(), before, "exactly the state before");
    }

    #[test]
    fn restore_keeps_non_string_values_exactly() {
        let dword = RegValue {
            kind: 4,
            data: vec![1, 0, 0, 0],
        };
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put_raw(OPEN_CMD, "DelegateExecute", dword.clone());
        apply(&reg, &backup, exe()).unwrap();
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.read(OPEN_CMD, "DelegateExecute").unwrap(), Some(dword));
    }

    #[test]
    fn applying_twice_writes_nothing_the_second_time() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        apply(&reg, &backup, exe()).unwrap();
        let first = backup.load().unwrap();
        let writes = reg.writes();
        let again = apply(&reg, &backup, exe()).unwrap();
        assert_eq!(again, Applied::default());
        assert_eq!(reg.writes(), writes, "no registry writes");
        assert_eq!(backup.load().unwrap(), first, "the originals are kept");
        // The original survives any number of applies.
        restore(&reg, &backup).unwrap();
        assert_eq!(
            reg.text(OPEN_CMD, "DelegateExecute").as_deref(),
            Some(STOCK_DELEGATE)
        );
    }

    /// With the setting on since before Arke took "Open in new window" (#1528), it is added at the
    /// next start, backed up like the rest: another program's values come back when it goes off,
    /// one that says the same as Arke's included.
    #[test]
    fn open_in_new_window_joins_a_registration_that_lacks_it() {
        const OTHER: &str = r#""D:\Other\fm.exe" "%1""#;
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put(NEW_WINDOW_CMD, "", OTHER);
        reg.put_raw(THIS_PC, "LaunchExplorerFlags", RegValue::dword(1));
        reg.put(THIS_PC_CMD, "DelegateExecute", STOCK_DELEGATE);
        let before = reg.snapshot();
        let older: Vec<Spec> = specs(exe(), false, VerbMode::Com)
            .into_iter()
            .filter(|spec| !spec.key.contains(NEW_WINDOW_VERB))
            .collect();
        apply_specs(&reg, &backup, &older).unwrap();
        assert_eq!(reg.text(NEW_WINDOW_CMD, "").as_deref(), Some(OTHER));

        let applied = apply_mode(&reg, &backup, exe(), false, VerbMode::Com).unwrap();
        assert_eq!((applied.written, applied.repaired), (12, 0));
        assert_eq!(
            reg.text(NEW_WINDOW_CMD, "").as_deref(),
            Some(r#""C:\Apps\Arke\arke.exe" --new-window "%1""#)
        );
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.snapshot(), before);
    }

    #[test]
    fn a_moved_exe_is_repaired_at_the_next_apply() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, exe()).unwrap();
        let moved = Path::new(r"E:\Portable\arke.exe");
        let applied = apply(&reg, &backup, moved).unwrap();
        assert_eq!(
            applied,
            Applied {
                written: 5,
                repaired: 5,
                dropped: 0
            }
        );
        assert_eq!(
            reg.text(EXPLORE_CMD, "").unwrap(),
            cmd(r"E:\Portable\arke.exe")
        );
        assert_eq!(
            reg.text(WIN_E_CMD, "").as_deref(),
            Some(r#""E:\Portable\arke.exe" --home"#)
        );
        // The repair did not turn Arke's old command into the "original".
        restore(&reg, &backup).unwrap();
        assert!(reg.snapshot().is_empty(), "{:?}", reg.snapshot());
    }

    #[test]
    fn a_partial_state_is_completed_and_still_restores() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put(EXPLORE_CMD, "", &cmd(r"D:\Other\fm.exe"));
        let before = reg.snapshot();
        apply(&reg, &backup, exe()).unwrap();
        // Some of it went missing again (an interrupted run, a cleanup tool).
        reg.delete_value(WIN_E_CMD, "DelegateExecute").unwrap();
        reg.delete_value(OPEN_CMD, "").unwrap();
        let fixed = apply(&reg, &backup, exe()).unwrap();
        assert_eq!(fixed.written, 2);
        assert_eq!(reg.text(WIN_E_CMD, "DelegateExecute").as_deref(), Some(""));
        assert_eq!(reg.text(OPEN_CMD, "").unwrap(), cmd(EXE));
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.snapshot(), before);
    }

    /// COM mode points the folder verbs at Arke's class; switching modes either way never takes
    /// Arke's own empty value or class id for what was there before, and turning off removes the
    /// class with the rest (#340).
    #[test]
    fn com_mode_delegates_to_arkes_class_and_restores_cleanly() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        let before = reg.snapshot();
        apply_mode(&reg, &backup, exe(), true, VerbMode::Command).unwrap();
        assert_eq!(reg.text(COM_SERVER, "").unwrap(), format!(r#""{EXE}""#));
        assert!(!uses_com(&reg));
        let applied = apply_mode(&reg, &backup, exe(), true, VerbMode::Com).unwrap();
        assert!(uses_com(&reg));
        assert_eq!(applied.written, 3, "only the three DelegateExecute values");
        assert_eq!(
            reg.text(NEW_WINDOW_CMD, "DelegateExecute").as_deref(),
            Some(ARKE_CLSID)
        );
        assert_eq!(applied.repaired, 0);
        for key in [OPEN_CMD, EXPLORE_CMD] {
            assert_eq!(
                reg.text(key, "DelegateExecute").as_deref(),
                Some(ARKE_CLSID)
            );
            assert_eq!(reg.text(key, "").unwrap(), cmd(EXE));
        }
        assert_eq!(reg.text(WIN_E_CMD, "DelegateExecute").as_deref(), Some(""));
        apply_mode(&reg, &backup, exe(), true, VerbMode::Command).unwrap();
        apply_mode(&reg, &backup, exe(), true, VerbMode::Com).unwrap();
        let saved = backup.load().unwrap().unwrap();
        let open = saved
            .entries
            .iter()
            .find(|e| e.key == OPEN_CMD && e.value == "DelegateExecute")
            .unwrap();
        assert_eq!(open.prior, Some(RegValue::sz(STOCK_DELEGATE)));
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.snapshot(), before);
    }

    /// The COM class goes in on its own, backed up, without touching the folder verbs; COM mode
    /// then writes the verbs straight to Arke's class id, and turning off restores it all (#540).
    #[test]
    fn the_com_class_is_registered_before_the_folder_verbs() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        let before = reg.snapshot();
        let class = register_com_class(&reg, &backup, exe()).unwrap();
        assert_eq!(class.written, 1);
        assert_eq!(reg.text(COM_SERVER, "").unwrap(), format!(r#""{EXE}""#));
        assert_eq!(
            reg.text(OPEN_CMD, "DelegateExecute").as_deref(),
            Some(STOCK_DELEGATE),
            "the folder verbs are not touched"
        );
        assert_eq!(reg.text(OPEN_CMD, ""), None);
        assert_eq!(reg.text(EXPLORE_CMD, "DelegateExecute"), None);
        let saved = backup.load().unwrap().unwrap();
        assert!(
            saved.entries.iter().all(|e| e.key == COM_SERVER),
            "only the class is backed up so far: {saved:?}"
        );

        let writes = reg.writes();
        let verbs = apply_mode(&reg, &backup, exe(), false, VerbMode::Com).unwrap();
        assert_eq!(
            verbs.written, 18,
            "three commands, as many DelegateExecute values, and four of each of three places"
        );
        assert_eq!(reg.writes() - writes, 18, "the class is not written again");
        for key in [OPEN_CMD, EXPLORE_CMD, NEW_WINDOW_CMD] {
            assert_eq!(
                reg.text(key, "DelegateExecute").as_deref(),
                Some(ARKE_CLSID)
            );
        }
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.snapshot(), before);

        // The class alone, as left when the setting goes off right after it.
        let reg = MemoryRegistry::default();
        register_com_class(&reg, &backup, exe()).unwrap();
        restore(&reg, &backup).unwrap();
        assert!(reg.snapshot().is_empty(), "{:?}", reg.snapshot());
    }

    /// Restore puts the commands back first and the class last, whatever the backup's order
    /// (#540).
    #[test]
    fn values_are_put_back_commands_first_and_the_class_last() {
        let entry = |key: &str, value: &str| BackupEntry {
            key: key.into(),
            value: value.into(),
            ours: Pattern::Delegate,
            prior: None,
        };
        // As this build saves them: the class first, each DelegateExecute before its command.
        let mut entries = vec![
            entry(COM_SERVER, ""),
            entry(OPEN_CMD, "DelegateExecute"),
            entry(OPEN_CMD, ""),
            entry(EXPLORE_CMD, "DelegateExecute"),
            entry(EXPLORE_CMD, ""),
            entry(WIN_E_CMD, "DelegateExecute"),
            entry(WIN_E_CMD, ""),
        ];
        in_put_back_order(&mut entries);
        let order: Vec<(&str, &str)> = entries
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            order,
            [
                (OPEN_CMD, ""),
                (EXPLORE_CMD, ""),
                (WIN_E_CMD, ""),
                (OPEN_CMD, "DelegateExecute"),
                (EXPLORE_CMD, "DelegateExecute"),
                (WIN_E_CMD, "DelegateExecute"),
                (COM_SERVER, ""),
            ]
        );
    }

    #[test]
    fn describes_the_com_class() {
        let reg = MemoryRegistry::default();
        apply_mode(&reg, &MemoryBackup::default(), exe(), false, VerbMode::Com).unwrap();
        let lines = describe(&reg, exe());
        assert_eq!(
            lines[0],
            "- folder open: this Arke, DelegateExecute Arke's COM class"
        );
        assert_eq!(lines[4], "- COM class: this Arke");
        reg.put(COM_SERVER, "", r#""D:\Old\arke.exe""#);
        assert_eq!(
            describe(&reg, exe())[4],
            "- COM class: another exe (arke.exe)"
        );
    }

    #[test]
    fn a_backup_with_no_writes_after_it_restores_cleanly() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        let before = reg.snapshot();
        apply(&reg, &backup, exe()).unwrap();
        // As if the process died right after saving the backup: undo every write.
        for spec in specs(exe(), true, VerbMode::Command) {
            if spec.key == OPEN_CMD && spec.value == "DelegateExecute" {
                reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
            } else {
                reg.delete_value(&spec.key, spec.value).unwrap();
            }
        }
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.snapshot(), before);
    }

    #[test]
    fn something_changed_by_another_program_is_not_clobbered_on_restore() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, exe()).unwrap();
        reg.put(EXPLORE_CMD, "", &cmd(r"D:\Newer\fm.exe"));
        let done = restore(&reg, &backup).unwrap();
        assert_eq!(done.left_alone, 1);
        assert_eq!(reg.text(EXPLORE_CMD, "").unwrap(), cmd(r"D:\Newer\fm.exe"));
        assert!(reg.text(OPEN_CMD, "").is_none(), "the rest is still undone");
    }

    #[test]
    fn a_foreign_change_after_apply_becomes_the_new_original() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, exe()).unwrap();
        reg.put(OPEN_CMD, "", &cmd(r"D:\Newer\fm.exe"));
        apply(&reg, &backup, exe()).unwrap();
        restore(&reg, &backup).unwrap();
        assert_eq!(reg.text(OPEN_CMD, "").unwrap(), cmd(r"D:\Newer\fm.exe"));
    }

    #[test]
    fn restore_without_a_backup_removes_only_arkes_own_values() {
        let reg = MemoryRegistry::default();
        let backup = MemoryBackup::default();
        apply(&reg, &backup, exe()).unwrap();
        *backup.0.lock() = None;
        // Someone else's verb in the same class is untouched.
        reg.put(r"Software\Classes\Folder\shell\other\command", "", "x");
        let done = restore(&reg, &backup).unwrap();
        assert!(!done.had_backup);
        let keys: Vec<String> = reg.snapshot().into_iter().map(|(k, _, _)| k).collect();
        assert!(
            keys.iter()
                .all(|k| k.starts_with(r"software\classes\folder"))
        );
        assert!(keys.contains(&r"software\classes\folder\shell\other\command".into()));
        assert!(reg.text(OPEN_CMD, "DelegateExecute").is_none());
        assert!(reg.text(OPEN_CMD, "").is_none());
        // Nothing to do at all is fine too.
        restore(&MemoryRegistry::default(), &MemoryBackup::default()).unwrap();
    }

    #[test]
    fn patterns_recognise_only_arke_commands() {
        let cmd_pattern = Pattern::Command(r#" "%1""#.into());
        assert!(cmd_pattern.matches(&RegValue::sz(&cmd(r"C:\x y\Arke.EXE"))));
        assert!(!cmd_pattern.matches(&RegValue::sz(&cmd(r"C:\x\other.exe"))));
        assert!(!cmd_pattern.matches(&RegValue::sz(r#""C:\x\arke.exe" --home"#)));
        assert!(!cmd_pattern.matches(&RegValue::sz(r"C:\x\arke.exe %1")));
        assert_eq!(
            registered_exe(r#""C:\a\arke.exe" --home"#),
            Some(PathBuf::from(r"C:\a\arke.exe"))
        );
    }

    #[test]
    fn keys_outside_classes_are_refused() {
        assert!(check_allowed(r"Software\Classes\Folder\shell").is_ok());
        assert!(check_allowed(r"Software\Microsoft\Windows\Run").is_err());
        assert!(check_allowed(r"Software\Classes").is_err());
        assert!(check_allowed(r"Software\ClassesEvil\x").is_err());
        assert!(check_allowed("Software\\Classe\u{e9}\\x").is_err());
    }

    #[test]
    fn the_backup_file_round_trips_and_a_broken_one_is_set_aside() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let file = FileBackup(dir.join(BACKUP_FILE));
        assert!(file.load().unwrap().is_none());
        let reg = MemoryRegistry::default();
        reg.put(OPEN_CMD, "DelegateExecute", STOCK_DELEGATE);
        apply(&reg, &file, exe()).unwrap();
        let saved = file.load().unwrap().unwrap();
        assert_eq!(saved.version, 1);
        assert!(saved.entries.iter().any(|e| e.key == OPEN_CMD
            && e.value == "DelegateExecute"
            && e.prior == Some(RegValue::sz(STOCK_DELEGATE))));
        restore(&reg, &file).unwrap();
        assert!(!dir.join(BACKUP_FILE).exists());
        std::fs::write(dir.join(BACKUP_FILE), b"{ not json").unwrap();
        assert!(file.load().unwrap().is_none());
        assert!(dir.join("folder-handler-backup.json.bad").exists());
    }
}
