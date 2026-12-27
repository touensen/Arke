// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's identity on the taskbar: its AppUserModelID, and what a pinned window starts (#589).
//!
//! Without one, Windows groups and pins a window by the process it belongs to and pins that
//! process's command line. Windows opened later by the resident Arke belong to `arke.exe
//! --background`, so a pin made from one of them started Arke in the background: no window, and
//! nothing seemed to happen. Each window now names Arke's ID and the relaunch command, a plain
//! `arke.exe`; Windows only uses a window's relaunch command when the window has an ID of its own.
//! The process takes the same ID (its jump list is the one shown on that taskbar button), and so do
//! the shortcuts Arke and its installer make, so a pin from the Start menu groups with the windows.
//!
//! The installed copy (the installer's) is `Koimsurai.Arke`; any other copy (portable, winget's,
//! a build) gets an ID of its own from where its exe is, so two copies don't share a taskbar
//! button or a jump list, as before when Windows derived the ID from the exe path.
//!
//! A window's properties must be taken off before it is gone, or Windows keeps them: that is done
//! as it is destroyed ([`forget_window`]).
//!
//! Pins made before Arke had its ID are shortcuts without one: Windows would show them as a
//! button apart from Arke's windows. Once per ID, Arke gives its ID to the user's pinned shortcuts
//! that start this very exe ([`update_shortcuts`]), as Chromium does when its ID changes: the
//! taskbar's own pins and the shortcuts Windows made for pins of programs that had none, plus
//! Arke's Start menu shortcut. A pin of a window that took `--background` along loses it there,
//! so it opens a window again. Shortcuts of anything else are never opened for writing, and no
//! pin is made or removed.

use std::path::{Path, PathBuf};

use arke_core::wide;
use parking_lot::Mutex;
use windows::Win32::Foundation::{E_OUTOFMEMORY, HWND, PROPERTYKEY};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand,
    PKEY_AppUserModel_RelaunchDisplayNameResource, PKEY_AppUserModel_RelaunchIconResource,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IShellLinkW, SetCurrentProcessExplicitAppUserModelID};
use windows::core::PCWSTR;

use crate::types::WindowRef;

/// The installed copy's ID (the installer's shortcuts carry it too, `installer/arke.iss`).
pub const INSTALLED: &str = "Koimsurai.Arke";

/// What a relaunch shows: Arke's name.
const DISPLAY_NAME: &str = "Arke";

/// The window properties Arke sets, the ID first.
const KEYS: [PROPERTYKEY; 4] = [
    PKEY_AppUserModel_ID,
    PKEY_AppUserModel_RelaunchCommand,
    PKEY_AppUserModel_RelaunchDisplayNameResource,
    PKEY_AppUserModel_RelaunchIconResource,
];

/// What [`KEYS`] are called in the log, in the same order.
const KEY_NAMES: [&str; 4] = [
    "AppUserModelID",
    "RelaunchCommand",
    "RelaunchDisplayNameResource",
    "RelaunchIconResource",
];

/// Arke's windows with properties set ([`label_window`]), by HWND.
static LABELED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// The ID of the copy at `exe`: [`INSTALLED`] for the installer's copy (`installed`), else one of
/// its own from the exe's path, the same for every spelling of it.
pub fn for_exe(exe: &Path, installed: bool) -> String {
    if installed {
        return INSTALLED.to_owned();
    }
    let path = exe.to_string_lossy().to_lowercase();
    format!(
        "{INSTALLED}.{:016x}",
        arke_core::hash::fnv1a(path.as_bytes())
    )
}

/// What a pinned window starts: the exe alone, quoted.
pub fn relaunch_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// The icon a pinned window shows: the exe's own.
fn icon_resource(exe: &Path) -> String {
    format!("{},0", exe.display())
}

/// Gives this process the ID `id`, before it opens a window or writes its jump list. Logged
/// when Windows refuses: the windows then go by the exe again.
pub fn set_for_process(id: &str) {
    let name = id;
    let id = wide(id);
    // SAFETY: id is NUL-terminated and outlives the call.
    let result = unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(id.as_ptr())) };
    if let Err(err) = &result {
        log::warn!("no AppUserModelID for the process: {err}");
    }
    note_step(&format!("process AppUserModelID {name}"), &result);
}

/// The steps of the taskbar identity already logged in this run, with their outcome.
static STEPS_LOGGED: arke_core::once::Seen = arke_core::once::Seen::new();

/// What [`note_step`] says about a step: the case (the step with its outcome, so each outcome is
/// logged once) and the line.
fn step_line(step: &str, result: &windows::core::Result<()>) -> (String, String) {
    match result {
        Ok(()) => (format!("{step} ok"), format!("taskbar: {step} set")),
        Err(err) => {
            let code = err.code().0.cast_unsigned();
            (
                format!("{step} {code:#010x}"),
                format!("taskbar: {step} not set, HRESULT {code:#010x}: {err}"),
            )
        }
    }
}

/// Logs how a step of the taskbar identity went, once per run for each outcome: there is a
/// window each time, and a failure repeats for every one of them.
fn note_step(step: &str, result: &windows::core::Result<()>) {
    let (case, line) = step_line(step, result);
    if STEPS_LOGGED.first(&case) {
        log::info!("{line}");
    }
}

/// Gives the shortcut `link` (before it is saved) the ID `id`, so that pinned from the Start
/// menu it shares the taskbar button of the windows.
pub fn set_for_link(link: &IShellLinkW, id: &str) -> windows::core::Result<()> {
    use windows::core::Interface as _;
    let store: IPropertyStore = link.cast()?;
    let value = crate::windows::jumplist::string_variant(id)
        .ok_or_else(|| windows::core::Error::from(E_OUTOFMEMORY))?;
    let key = PKEY_AppUserModel_ID;
    // SAFETY: a COM call on the link's property store; key and value outlive it.
    unsafe { store.SetValue(&raw const key, &raw const value) }?;
    // SAFETY: a COM call on the link's property store.
    unsafe { store.Commit() }
}

/// The property store of `hwnd`, one of this process's windows.
fn store_of(hwnd: isize) -> windows::core::Result<IPropertyStore> {
    // SAFETY: hwnd is one of this process's live windows (the caller's word).
    let store = unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(HWND(hwnd as *mut _)) };
    if let Err(err) = &store {
        log::debug!("no property store for window {hwnd:#x}: {err}");
    }
    store
}

/// Gives `window`, one of Arke's live windows, the ID `id` and the relaunch command of the exe at
/// `exe`: pinned, it starts a plain `arke.exe` with its icon. UI thread.
pub fn label_window(window: WindowRef, id: &str, exe: &Path) {
    let hwnd = window.raw();
    let store = match store_of(hwnd) {
        Ok(store) => store,
        Err(err) => {
            note_step("window property store", &Err(err));
            return;
        }
    };
    note_step("window property store", &Ok(()));
    let texts = [
        id.to_owned(),
        relaunch_command(exe),
        DISPLAY_NAME.to_owned(),
        icon_resource(exe),
    ];
    for ((key, text), name) in KEYS.iter().zip(texts).zip(KEY_NAMES) {
        let Some(value) = crate::windows::jumplist::string_variant(&text) else {
            continue;
        };
        // SAFETY: a COM call on the window's store; key and value outlive it. The store keeps a
        // copy of the value, which is freed when it drops.
        let result = unsafe { store.SetValue(key, &raw const value) };
        if let Err(err) = &result {
            log::debug!("window {hwnd:#x} keeps no taskbar property: {err}");
        }
        note_step(&format!("window {name}"), &result);
    }
    let mut labeled = LABELED.lock();
    if !labeled.contains(&hwnd) {
        labeled.push(hwnd);
    }
}

/// Gives the notification area icon's window `hwnd` the ID Arke's name: Windows says a notification
/// is from the program with the ID, by its Start menu shortcut, and shows the ID itself where there
/// is none, as for a portable copy ("Koimsurai.Arke.8a9d…"). Taken off by [`forget_window`]. UI
/// thread.
pub(crate) fn name_notifier(hwnd: isize) {
    if LABELED.lock().contains(&hwnd) {
        return;
    }
    let result = store_of(hwnd).and_then(|store| {
        let value = crate::windows::jumplist::string_variant(DISPLAY_NAME)
            .ok_or_else(|| windows::core::Error::from(E_OUTOFMEMORY))?;
        let key = PKEY_AppUserModel_ID;
        // SAFETY: a COM call on the window's store; key and value outlive it.
        unsafe { store.SetValue(&raw const key, &raw const value) }
    });
    match result {
        Ok(()) => LABELED.lock().push(hwnd),
        Err(err) => log::info!("notifications go by Arke's AppUserModelID: {err}"),
    }
}

/// Takes the properties [`label_window`] set off the window `hwnd` as it is destroyed (GPUI's
/// `WM_DESTROY` handler): Windows keeps them otherwise. Any other window is left alone.
pub fn forget_window(hwnd: isize) {
    {
        let mut labeled = LABELED.lock();
        let Some(at) = labeled.iter().position(|&h| h == hwnd) else {
            return;
        };
        labeled.swap_remove(at);
    }
    let Ok(store) = store_of(hwnd) else {
        return;
    };
    let empty = PROPVARIANT::default();
    for key in &KEYS {
        // SAFETY: a COM call on the window's store; key and the empty value outlive it.
        if let Err(err) = unsafe { store.SetValue(key, &raw const empty) } {
            log::debug!("window {hwnd:#x}: taskbar property not taken off: {err}");
        }
    }
}

// ───────────────────────── Pins made before the ID ─────────────────────────

/// Where Windows keeps the user's taskbar pins, under `appdata` (`%APPDATA%`): the pins, and the
/// shortcuts it made for programs pinned without one of their own (a folder per program).
pub fn pin_folders(appdata: &Path) -> [PathBuf; 2] {
    let pinned = appdata
        .join("Microsoft")
        .join("Internet Explorer")
        .join("Quick Launch")
        .join("User Pinned");
    [pinned.join("TaskBar"), pinned.join("ImplicitAppShortcuts")]
}

/// How deep [`shortcuts_in`] looks into subfolders: Windows puts one folder per program.
const PIN_DEPTH: usize = 2;

/// The `.lnk` files in `folder`, and with `deep` in its subfolders too (two levels). A folder that
/// isn't there, or can't be read, has none.
pub fn shortcuts_in(folder: &Path, deep: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut pending = vec![(folder.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Not followed: a link to a folder elsewhere isn't Windows' own.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if deep && depth < PIN_DEPTH {
                    pending.push((path, depth + 1));
                }
            } else if kind.is_file() && is_lnk(&path) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// A `.lnk` file, by its name.
fn is_lnk(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
}

/// Whether a shortcut whose target is `target` starts the exe `exe`: the same path however it is
/// spelled (case, `/`, `\\?\`). An empty target (a shortcut to something that isn't a file) never
/// is.
pub fn starts_exe(target: &Path, exe: &Path) -> bool {
    !target.as_os_str().is_empty() && arke_core::path::same(target, exe)
}

/// What [`update_shortcuts`] did.
#[derive(Debug, Default)]
pub struct ShortcutsUpdated {
    /// The shortcuts that now carry the ID.
    pub updated: Vec<PathBuf>,
    /// Arke's shortcuts that couldn't be read or written (read-only, say); each is logged.
    pub failed: usize,
}

/// Gives each of `shortcuts` that starts the exe `exe` the ID `id`, when it doesn't carry it yet,
/// and saves it. Arguments that `process_flags` says are only the flags of one of Arke's own
/// processes (`--background`: what a pin of a window took along before the ID) go too, as such a
/// pin started Arke with no window. Any other shortcut is only read. Background thread;
/// initializes COM.
pub fn update_shortcuts(
    shortcuts: &[PathBuf],
    exe: &Path,
    id: &str,
    process_flags: &dyn Fn(&str) -> bool,
) -> Result<ShortcutsUpdated, crate::error::PlatformError> {
    let _com = crate::windows::fileops::Com::init()?;
    let mut done = ShortcutsUpdated::default();
    for path in shortcuts {
        match update_shortcut(path, exe, id, process_flags) {
            Ok(true) => done.updated.push(path.clone()),
            Ok(false) => {}
            Err(err) => {
                log::info!("{} keeps its AppUserModelID: {err}", path.display());
                done.failed += 1;
            }
        }
    }
    Ok(done)
}

/// [`update_shortcuts`] for one shortcut: whether it was changed. COM must be initialized on this
/// thread.
fn update_shortcut(
    path: &Path,
    exe: &Path,
    id: &str,
    process_flags: &dyn Fn(&str) -> bool,
) -> windows::core::Result<bool> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ, STGM_READWRITE,
    };
    use windows::Win32::UI::Shell::ShellLink;
    use windows::core::Interface as _;
    // SAFETY: COM is initialized on this thread (the caller's word). ShellLink is a built-in
    // Windows component, not a third-party extension.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    let file: IPersistFile = link.cast()?;
    let path_w = wide(path.as_os_str());
    // Read only: the file is written below only if it is Arke's.
    // SAFETY: a COM call on the link; path_w is NUL-terminated and outlives it.
    unsafe { file.Load(PCWSTR(path_w.as_ptr()), STGM_READ) }?;
    if !target_of(&link).is_some_and(|target| starts_exe(&target, exe)) {
        return Ok(false);
    }
    // Arke's: loaded again to write, since a shortcut loaded to read keeps its properties
    // read-only (setting the ID failed with STG_E_ACCESSDENIED).
    // SAFETY: as above.
    unsafe { file.Load(PCWSTR(path_w.as_ptr()), STGM_READWRITE) }?;
    let store: IPropertyStore = link.cast()?;
    let key = PKEY_AppUserModel_ID;
    // SAFETY: a COM call on the link's property store; key outlives it.
    let now = unsafe { store.GetValue(&raw const key) }?;
    let args = arguments_of(&link);
    let flags_only = !args.trim().is_empty() && process_flags(&args);
    let has_id = now.to_string() == id;
    if has_id && !flags_only {
        return Ok(false);
    }
    if !has_id {
        set_for_link(&link, id)?;
    }
    if flags_only {
        let none = wide("");
        // SAFETY: a COM call on the link; the empty string is NUL-terminated and outlives it.
        unsafe { link.SetArguments(PCWSTR(none.as_ptr())) }?;
    }
    // SAFETY: a COM call on the link; path_w is NUL-terminated and outlives it.
    unsafe { file.Save(PCWSTR(path_w.as_ptr()), true) }?;
    Ok(true)
}

/// The arguments a shortcut starts its file with (empty when none or unreadable).
fn arguments_of(link: &IShellLinkW) -> String {
    let mut buf = vec![0u16; 32_768];
    // SAFETY: a COM call on the link; the buffer is writable for its whole length.
    if unsafe { link.GetArguments(&mut buf) }.is_err() {
        return String::new();
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// The file a shortcut starts, `None` when it starts no file (a shell item, a URL).
fn target_of(link: &IShellLinkW) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32_768];
    // Flags 0: the long path, environment variables expanded.
    // SAFETY: a COM call on the link; the buffer is writable for its whole length, and no find
    // data is asked for.
    unsafe { link.GetPath(&mut buf, std::ptr::null_mut(), 0) }.ok()?;
    let len = buf.iter().position(|&c| c == 0)?;
    (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Tells the shell the shortcuts in `updated` changed, so the taskbar reads them again: each one
/// (`SHCNE_UPDATEITEM`), then, when there were any, that associations changed
/// (`SHCNE_ASSOCCHANGED`), what Chromium sends after it rewrites shortcuts. That happens once per
/// ID at most. Background thread.
pub fn announce(updated: &[PathBuf]) {
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    if updated.is_empty() {
        return;
    }
    crate::windows::shell_notify::tell_updated(updated);
    // SAFETY: an event without items, as the documentation asks for SHCNE_ASSOCCHANGED.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taskbar_step_is_logged_once_per_outcome() {
        let denied =
            windows::core::Error::from(windows::core::HRESULT(0x8007_0005_u32.cast_signed()));
        let (case, line) = step_line("window RelaunchCommand", &Err(denied));
        assert_eq!(case, "window RelaunchCommand 0x80070005");
        assert!(line.starts_with("taskbar: window RelaunchCommand not set, HRESULT 0x80070005"));
        let (case, line) = step_line("window RelaunchCommand", &Ok(()));
        assert_eq!(case, "window RelaunchCommand ok");
        assert_eq!(line, "taskbar: window RelaunchCommand set");
        let seen = arke_core::once::Seen::new();
        assert!(seen.first(&case));
        assert!(!seen.first(&case));
    }

    #[test]
    fn pins_are_where_windows_keeps_them() {
        let [taskbar, implicit] = pin_folders(Path::new(r"C:\Users\me\AppData\Roaming"));
        assert_eq!(
            taskbar,
            Path::new(
                r"C:\Users\me\AppData\Roaming\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"
            )
        );
        assert_eq!(
            implicit,
            Path::new(
                r"C:\Users\me\AppData\Roaming\Microsoft\Internet Explorer\Quick Launch\User Pinned\ImplicitAppShortcuts"
            )
        );
    }

    #[test]
    fn only_this_exe_counts() {
        let exe = Path::new(r"C:\Program Files\Arke\arke.exe");
        for same in [
            r"C:\Program Files\Arke\arke.exe",
            r"c:\program files\arke\ARKE.EXE",
            r"C:/Program Files/Arke/arke.exe",
            r"\\?\C:\Program Files\Arke\arke.exe",
        ] {
            assert!(starts_exe(Path::new(same), exe), "{same}");
        }
        for other in [
            r"C:\Program Files\Arke\unins000.exe",
            r"D:\Tools\Arke\arke.exe",
            r"C:\Program Files\Arke\arke.exe.bak",
            r"C:\Windows\explorer.exe",
            "",
        ] {
            assert!(!starts_exe(Path::new(other), exe), "{other}");
        }
    }

    /// A folder under %TEMP% for one test; only it is ever touched.
    fn scratch(tag: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("arke-test-pins-{tag}-"))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn shortcuts_are_found_in_the_pin_folders_only() {
        let root = scratch("find");
        let taskbar = root.path().join("TaskBar");
        let implicit = root.path().join("ImplicitAppShortcuts");
        std::fs::create_dir_all(taskbar.join("sub")).unwrap();
        std::fs::create_dir_all(implicit.join("abc").join("deeper").join("too deep")).unwrap();
        for file in [
            taskbar.join("Arke.lnk"),
            taskbar.join("notes.txt"),
            taskbar.join("sub").join("Nested.lnk"),
            implicit.join("abc").join("Program.LNK"),
            implicit.join("abc").join("deeper").join("Two.lnk"),
            implicit
                .join("abc")
                .join("deeper")
                .join("too deep")
                .join("Three.lnk"),
        ] {
            std::fs::write(&file, b"").unwrap();
        }
        assert_eq!(shortcuts_in(&taskbar, false), [taskbar.join("Arke.lnk")]);
        assert_eq!(
            shortcuts_in(&implicit, true),
            [
                implicit.join("abc").join("Program.LNK"),
                implicit.join("abc").join("deeper").join("Two.lnk"),
            ]
        );
        assert!(shortcuts_in(&root.path().join("missing"), true).is_empty());
    }

    /// Writes a shortcut at `path` to `target` with `args`, and the ID `id` if given.
    fn make_link(path: &Path, target: &Path, args: &str, id: Option<&str>) {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
        use windows::Win32::UI::Shell::ShellLink;
        use windows::core::Interface as _;
        // SAFETY: the test initialized COM on this thread.
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let target_w = wide(target.as_os_str());
        // SAFETY: a COM call on the link; the string outlives it.
        unsafe { link.SetPath(PCWSTR(target_w.as_ptr())) }.unwrap();
        let args_w = wide(args);
        // SAFETY: as above.
        unsafe { link.SetArguments(PCWSTR(args_w.as_ptr())) }.unwrap();
        if let Some(id) = id {
            set_for_link(&link, id).unwrap();
        }
        let file: IPersistFile = link.cast().unwrap();
        let path_w = wide(path.as_os_str());
        // SAFETY: as above.
        unsafe { file.Save(PCWSTR(path_w.as_ptr()), true) }.unwrap();
    }

    /// The ID and the arguments of the shortcut at `path`.
    fn read_link(path: &Path) -> (String, String) {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
        };
        use windows::Win32::UI::Shell::ShellLink;
        use windows::core::Interface as _;
        // SAFETY: the test initialized COM on this thread.
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let file: IPersistFile = link.cast().unwrap();
        let path_w = wide(path.as_os_str());
        // SAFETY: a COM call on the link; the string outlives it.
        unsafe { file.Load(PCWSTR(path_w.as_ptr()), STGM_READ) }.unwrap();
        let store: IPropertyStore = link.cast().unwrap();
        let key = PKEY_AppUserModel_ID;
        // SAFETY: a COM call on the store; key outlives it.
        let id = unsafe { store.GetValue(&raw const key) }
            .unwrap()
            .to_string();
        (id, arguments_of(&link))
    }

    /// Shortcuts in a temp folder, to stand-ins for the exe (text files: nothing is started).
    #[test]
    fn arkes_shortcuts_take_the_id_and_others_are_left_alone() {
        let _com = crate::windows::fileops::Com::init().unwrap();
        let dir = scratch("update");
        // In long form, as a shortcut gives its target: %TEMP% can be an 8.3 path (`RUNNER~1`).
        let root = arke_core::path::unverbatim(&std::fs::canonicalize(dir.path()).unwrap());
        let exe = root.join("arke.txt");
        let other = root.join("other.txt");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(&other, b"").unwrap();
        let link = |name: &str| root.join(name);
        make_link(&link("plain.lnk"), &exe, "", None);
        make_link(&link("old.lnk"), &exe, "", Some("Koimsurai.Arke.old"));
        make_link(&link("background.lnk"), &exe, "--background", None);
        make_link(&link("folder.lnk"), &exe, r#""C:\Work""#, None);
        make_link(&link("current.lnk"), &exe, "", Some(INSTALLED));
        make_link(&link("other.lnk"), &other, "--background", None);
        let other_written = std::fs::metadata(link("other.lnk"))
            .unwrap()
            .modified()
            .unwrap();
        let shortcuts = [
            "plain.lnk",
            "old.lnk",
            "background.lnk",
            "folder.lnk",
            "current.lnk",
            "other.lnk",
        ]
        .map(link);
        let flags = |args: &str| args.trim() == "--background";

        let done = update_shortcuts(&shortcuts, &exe, INSTALLED, &flags).unwrap();
        assert_eq!(
            done.updated,
            ["plain.lnk", "old.lnk", "background.lnk", "folder.lnk"].map(link)
        );
        assert_eq!(done.failed, 0);
        assert_eq!(
            read_link(&link("plain.lnk")),
            (INSTALLED.to_owned(), String::new())
        );
        assert_eq!(read_link(&link("old.lnk")).0, INSTALLED);
        assert_eq!(
            read_link(&link("background.lnk")),
            (INSTALLED.to_owned(), String::new()),
            "a pin that started Arke with no window starts a plain one"
        );
        assert_eq!(
            read_link(&link("folder.lnk")),
            (INSTALLED.to_owned(), r#""C:\Work""#.to_owned()),
            "a folder argument stays"
        );
        assert_eq!(
            read_link(&link("other.lnk")),
            (String::new(), "--background".to_owned()),
            "another program's shortcut is not changed"
        );
        let still = std::fs::metadata(link("other.lnk"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(still, other_written, "nor written");

        let again = update_shortcuts(&shortcuts, &exe, INSTALLED, &flags).unwrap();
        assert!(again.updated.is_empty(), "nothing left to do");
    }

    #[test]
    fn the_installed_copy_has_the_installers_id() {
        assert_eq!(
            for_exe(Path::new(r"C:\Program Files\Arke\arke.exe"), true),
            "Koimsurai.Arke"
        );
    }

    #[test]
    fn another_copy_has_an_id_of_its_own_from_its_path() {
        let portable = for_exe(Path::new(r"D:\Tools\Arke\arke.exe"), false);
        assert!(portable.starts_with("Koimsurai.Arke."), "{portable}");
        assert_ne!(portable, INSTALLED);
        assert_eq!(
            portable,
            for_exe(Path::new(r"d:\tools\ARKE\Arke.exe"), false),
            "the same exe however it is spelled"
        );
        assert_ne!(
            portable,
            for_exe(Path::new(r"D:\Build\target\debug\arke.exe"), false),
            "a build elsewhere is another copy"
        );
        // Windows takes at most 128 characters, without spaces.
        assert!(portable.len() <= 128 && !portable.contains(' '));
    }

    /// A shortcut made in memory only, never saved.
    #[test]
    fn a_shortcut_takes_the_id() {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::ShellLink;
        let _com = crate::windows::fileops::Com::init().unwrap();
        // SAFETY: COM is initialized above.
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
        assert!(set_for_link(&link, INSTALLED).is_ok());
    }

    #[test]
    fn a_pin_starts_the_exe_alone() {
        let exe = Path::new(r"C:\Program Files\Arke\arke.exe");
        assert_eq!(relaunch_command(exe), r#""C:\Program Files\Arke\arke.exe""#);
        assert!(
            !relaunch_command(exe).contains("--"),
            "never the resident process's flags"
        );
        assert_eq!(icon_resource(exe), r"C:\Program Files\Arke\arke.exe,0");
    }
}
