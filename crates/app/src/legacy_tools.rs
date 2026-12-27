// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Converts the TeraCopy and QuickLook switches of Arke before 0.10 (`use_teracopy`,
//! `space_quicklook`) to the generic external copy and preview programs (`external.rs`), so a user
//! who had one on keeps the same hand-off: it finds where that program is, once, while reading a
//! settings file that still has the old switch on. Nothing else uses it; it can go once settings
//! files from 0.9 no longer need converting.
//!
//! - TeraCopy: `TeraCopy\TeraCopy.exe` in the Program Files folders. Its documented command line
//!   is `TeraCopy.exe Copy|Move <source> <target>`, where the source may be `*"<list file>"`.
//! - QuickLook: `QuickLook.exe` in its default install folders (per user under
//!   `%LOCALAPPDATA%\Programs`, Program Files, Scoop's `apps\quicklook\current`), then in the
//!   setup exe's uninstall entry (`InstallLocation`, read only), then through its Start menu and
//!   Startup shortcuts, which follow a folder chosen in the installer or a portable copy.
//!   Arke wrote one line to QuickLook's named pipe, `\\.\pipe\QuickLook.App.Pipe.<user SID>`
//!   (`QuickLook.App.PipeMessages.Toggle|<path>`, UTF-8), and started `QuickLook.exe "<path>"`
//!   when the pipe wasn't there. [`quicklook_setting`] is that, in the pipe form of the external
//!   preview program with the exe as its fallback.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::settings::Settings;

/// The arguments that make TeraCopy run a copy or move as Arke handed it before.
pub(crate) const TERACOPY_ARGS: &str = "{op} *{list} {dest}";
/// What QuickLook is sent for a preview: its pipe, then the line it reads (`external.rs`).
const QUICKLOOK_PIPE: &str =
    r"pipe:\\.\pipe\QuickLook.App.Pipe.{sid} QuickLook.App.PipeMessages.Toggle|{file}";

/// The external preview setting that does what `space_quicklook` did: the pipe, then QuickLook's
/// exe as the fallback when it was found. Without the exe the pipe stands alone, and Space opens
/// Arke's own Quick Look while QuickLook isn't running.
pub(crate) fn quicklook_setting(exe: Option<&Path>) -> String {
    match exe {
        Some(exe) => format!(
            "{QUICKLOOK_PIPE} || {}",
            crate::external::command_line(exe, "{file}")
        ),
        None => QUICKLOOK_PIPE.to_owned(),
    }
}

/// QuickLook's uninstall entry, written by its setup exe (MicaSetup, `KeyName` "QuickLook").
const UNINSTALL_KEYS: [&str; 2] = [
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\QuickLook",
    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\QuickLook",
];

/// Converts the old switches of a settings file being read (`bytes`) into `settings`' generic
/// programs ([`migrate_with`]). Tests never look for programs on this machine.
pub(crate) fn migrate(settings: &mut Settings, bytes: &[u8]) {
    let find: fn(Tool) -> Option<PathBuf> = if cfg!(test) { |_| None } else { find };
    migrate_with(settings, bytes, find);
}

/// Before 0.10 two switches handed work to one program each: `use_teracopy` (copies and moves
/// to TeraCopy) and `space_quicklook` (Space to QuickLook). A file with a switch on and no
/// generic setting yet gets the generic one set to that program with the same arguments, so
/// it works as before; `find` looks for the program, and only runs then.
/// The old keys are dropped on the next save, so this happens once. TeraCopy not found stays
/// off: it wasn't used then either. QuickLook was reached over its pipe, wherever it ran
/// from, so its setting is the pipe form, with the exe as the fallback when it was found.
fn migrate_with(settings: &mut Settings, bytes: &[u8], find: impl Fn(Tool) -> Option<PathBuf>) {
    const OLD: [(&str, &str, Tool); 2] = [
        ("use_teracopy", "external_copy", Tool::TeraCopy),
        ("space_quicklook", "external_preview", Tool::QuickLook),
    ];
    let has = |key: &str| bytes.windows(key.len()).any(|w| w == key.as_bytes());
    if !OLD.iter().any(|(old, ..)| has(old)) {
        return;
    }
    let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(bytes) else {
        return;
    };
    for (old, new, tool) in OLD {
        if map.get(old).and_then(serde_json::Value::as_bool) != Some(true) || map.contains_key(new)
        {
            continue;
        }
        let exe = find(tool);
        let line = match tool {
            Tool::TeraCopy => {
                let Some(exe) = exe else {
                    log::info!(
                        "{old} was on, but {tool:?} isn't installed where it was looked for"
                    );
                    continue;
                };
                crate::external::command_line(&exe, TERACOPY_ARGS)
            }
            Tool::QuickLook => quicklook_setting(exe.as_deref()),
        };
        log::info!("{old} became {new}: {line}");
        match tool {
            Tool::TeraCopy => settings.external_copy = line,
            Tool::QuickLook => settings.external_preview = line,
        }
    }
}

/// A program an old switch handed work to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    TeraCopy,
    QuickLook,
}

/// Where `tool` is installed, if it is found. Settings-load thread (touches the disk, reads the
/// registry, reads shortcuts with COM); only for a file that still has the old switch on.
fn find(tool: Tool) -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name);
    match tool {
        Tool::TeraCopy => teracopy_candidates(env)
            .into_iter()
            .find(|exe| exe.is_file()),
        Tool::QuickLook => find_quicklook(),
    }
}

/// Where an installed TeraCopy would be, from the Program Files environment variables.
fn teracopy_candidates(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for var in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = env(var) {
            let exe = PathBuf::from(dir).join("TeraCopy").join("TeraCopy.exe");
            if !out.contains(&exe) {
                out.push(exe);
            }
        }
    }
    out
}

/// Looks in QuickLook's install folders, its uninstall entry and its shortcuts, in that order.
fn find_quicklook() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let installed = || {
        UNINSTALL_KEYS.iter().find_map(|key| {
            [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .find_map(|root| {
                    crate::platform::windows::read_reg_string(root, key, "InstallLocation")
                })
                .filter(|dir| !dir.trim().is_empty())
        })
    };
    find_quicklook_with(
        |name| std::env::var_os(name),
        installed,
        |link| crate::platform::windows::read_shortcut(link).map(|(target, _)| target),
    )
}

/// [`find_quicklook`] with the environment, the uninstall entry's folder and shortcut reading
/// given.
fn find_quicklook_with(
    env: impl Fn(&str) -> Option<OsString>,
    install_location: impl FnOnce() -> Option<String>,
    shortcut_target: impl Fn(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let is_exe = |path: &Path| {
        path.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("QuickLook.exe"))
            && path.is_file()
    };
    if let Some(exe) = quicklook_candidates(&env)
        .into_iter()
        .find(|exe| exe.is_file())
    {
        return Some(exe);
    }
    if let Some(exe) = install_location()
        .map(|dir| PathBuf::from(dir.trim().trim_matches('"')).join("QuickLook.exe"))
        .filter(|exe| is_exe(exe))
    {
        return Some(exe);
    }
    quicklook_shortcuts(&env)
        .into_iter()
        .filter(|link| link.is_file())
        .filter_map(|link| shortcut_target(&link))
        .find(|target| is_exe(target))
}

/// QuickLook's shortcuts: the Start menu one its installers make (per user for the MSI, for all
/// users for a per-machine setup) and the Startup one it makes itself for "Run at startup".
fn quicklook_shortcuts(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let programs = |root: OsString| {
        PathBuf::from(root)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
    };
    let mut out = Vec::new();
    if let Some(roaming) = env("APPDATA") {
        let programs = programs(roaming);
        out.push(programs.join("QuickLook.lnk"));
        out.push(programs.join("Startup").join("QuickLook.lnk"));
    }
    if let Some(common) = env("ProgramData") {
        out.push(programs(common).join("QuickLook.lnk"));
    }
    out
}

/// Where an installed QuickLook would be, from environment variables, most likely first.
fn quicklook_candidates(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let exe = |dir: PathBuf| dir.join("QuickLook.exe");
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    if let Some(local) = env("LOCALAPPDATA") {
        push(exe(PathBuf::from(local).join("Programs").join("QuickLook")));
    }
    for var in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = env(var) {
            push(exe(PathBuf::from(dir).join("QuickLook")));
        }
    }
    let scoop = env("SCOOP")
        .map(PathBuf::from)
        .or_else(|| env("USERPROFILE").map(|home| PathBuf::from(home).join("scoop")));
    if let Some(scoop) = scoop {
        push(exe(scoop.join("apps").join("quicklook").join("current")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The TeraCopy and QuickLook switches of 0.9 become the generic programs with the same
    /// arguments, once, and only when the program is found; a file that already has the generic
    /// setting keeps it.
    #[test]
    fn old_teracopy_and_quicklook_switches_become_the_external_programs() {
        use crate::external::{Command, Preview, Use};
        let teracopy = PathBuf::from(r"C:\Program Files\TeraCopy\TeraCopy.exe");
        let quicklook = PathBuf::from(r"C:\Users\u\AppData\Local\Programs\QuickLook\QuickLook.exe");
        let looked = parking_lot::Mutex::new(Vec::new());
        let found = |tool: Tool| {
            looked.lock().push(tool);
            Some(match tool {
                Tool::TeraCopy => teracopy.clone(),
                Tool::QuickLook => quicklook.clone(),
            })
        };
        // Read like a settings file, then converted.
        let parse = |json: &[u8], find: &dyn Fn(Tool) -> Option<PathBuf>| {
            let mut settings: Settings = serde_json::from_slice(json).unwrap();
            migrate_with(&mut settings, json, find);
            settings
        };
        let old = br#"{"use_teracopy": true, "space_quicklook": true, "show_hidden": true}"#;
        let s = parse(old, &found);
        assert_eq!(
            s.external_copy,
            r#""C:\Program Files\TeraCopy\TeraCopy.exe" {op} *{list} {dest}"#
        );
        assert_eq!(
            s.external_preview,
            concat!(
                r"pipe:\\.\pipe\QuickLook.App.Pipe.{sid} QuickLook.App.PipeMessages.Toggle|{file}",
                r#" || "C:\Users\u\AppData\Local\Programs\QuickLook\QuickLook.exe" {file}"#
            )
        );
        assert!(s.show_hidden);
        // What the old hand-offs did: TeraCopy got moves too; QuickLook the item over its pipe,
        // and its exe when the pipe wasn't there.
        let copy = Command::parse(&s.external_copy, Use::Copy)
            .unwrap()
            .unwrap();
        assert_eq!(copy.program, teracopy);
        let move_op = crate::shell::FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a")],
            dest: PathBuf::from(r"D:\b"),
        };
        assert!(copy.takes(&move_op), "moves went to TeraCopy too");
        assert!(
            Preview::parse(&s.external_preview).is_some_and(|look| look.is_ok()),
            "the converted setting reads back"
        );

        // Saved without the old keys: read again, nothing is looked for or changed.
        looked.lock().clear();
        let saved = serde_json::to_vec(&s).unwrap();
        assert!(!saved.windows(12).any(|w| w == b"use_teracopy"));
        let again = parse(&saved, &found);
        assert_eq!(again, s);
        assert!(looked.lock().is_empty(), "converted once");

        // Switches off, or the program not found: off.
        let off = br#"{"use_teracopy": false, "space_quicklook": false}"#;
        let s = parse(off, &found);
        assert!(s.external_copy.is_empty() && s.external_preview.is_empty());
        assert!(looked.lock().is_empty(), "nothing to look for");
        // Not found: TeraCopy stays off. QuickLook was reached over its pipe wherever it ran, so
        // it keeps the pipe alone (Arke's Quick Look opens while it isn't running, as before).
        let s = parse(old, &|_| None);
        assert!(s.external_copy.is_empty());
        assert_eq!(
            s.external_preview,
            r"pipe:\\.\pipe\QuickLook.App.Pipe.{sid} QuickLook.App.PipeMessages.Toggle|{file}"
        );
        assert!(
            Preview::parse(&s.external_preview).is_some_and(|look| look.is_ok()),
            "the pipe alone reads back"
        );

        // A file that already has the generic setting (written by 0.10) keeps it.
        let both = br#"{"use_teracopy": true, "external_copy": "", "space_quicklook": true,
            "external_preview": "v.exe {file}"}"#;
        let s = parse(both, &found);
        assert_eq!(s.external_copy, "");
        assert_eq!(s.external_preview, "v.exe {file}");
    }

    #[test]
    fn teracopy_is_looked_for_in_both_program_files_folders_once() {
        let env = |name: &str| match name {
            "ProgramW6432" | "ProgramFiles" => Some(OsString::from(r"C:\Program Files")),
            "ProgramFiles(x86)" => Some(OsString::from(r"C:\Program Files (x86)")),
            _ => None,
        };
        assert_eq!(
            teracopy_candidates(env),
            [
                PathBuf::from(r"C:\Program Files\TeraCopy\TeraCopy.exe"),
                PathBuf::from(r"C:\Program Files (x86)\TeraCopy\TeraCopy.exe"),
            ]
        );
    }

    #[test]
    fn quicklook_is_looked_for_in_its_install_folders_and_scoop() {
        let env = |name: &str| match name {
            "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\u\AppData\Local")),
            "ProgramW6432" | "ProgramFiles" => Some(OsString::from(r"C:\Program Files")),
            "ProgramFiles(x86)" => Some(OsString::from(r"C:\Program Files (x86)")),
            "USERPROFILE" => Some(OsString::from(r"C:\Users\u")),
            _ => None,
        };
        assert_eq!(
            quicklook_candidates(env),
            [
                PathBuf::from(r"C:\Users\u\AppData\Local\Programs\QuickLook\QuickLook.exe"),
                PathBuf::from(r"C:\Program Files\QuickLook\QuickLook.exe"),
                PathBuf::from(r"C:\Program Files (x86)\QuickLook\QuickLook.exe"),
                PathBuf::from(r"C:\Users\u\scoop\apps\quicklook\current\QuickLook.exe"),
            ]
        );
        let scoop = |name: &str| (name == "SCOOP").then(|| OsString::from(r"D:\scoop"));
        assert_eq!(
            quicklook_candidates(scoop),
            [PathBuf::from(
                r"D:\scoop\apps\quicklook\current\QuickLook.exe"
            )]
        );
        let env = |name: &str| match name {
            "APPDATA" => Some(OsString::from(r"C:\Users\u\AppData\Roaming")),
            "ProgramData" => Some(OsString::from(r"C:\ProgramData")),
            _ => None,
        };
        let menu = r"Microsoft\Windows\Start Menu\Programs";
        assert_eq!(
            quicklook_shortcuts(env),
            [
                PathBuf::from(format!(r"C:\Users\u\AppData\Roaming\{menu}\QuickLook.lnk")),
                PathBuf::from(format!(
                    r"C:\Users\u\AppData\Roaming\{menu}\Startup\QuickLook.lnk"
                )),
                PathBuf::from(format!(r"C:\ProgramData\{menu}\QuickLook.lnk")),
            ]
        );
    }

    /// A sandbox folder under %TEMP%, removed on drop.
    struct Sandbox(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Sandbox {
        fn new(tag: &str) -> Self {
            let guard = tempfile::Builder::new()
                .prefix(&format!("arke-test-legacy-tools-{tag}-"))
                .tempdir()
                .expect("sandbox");
            Self(guard.path().to_path_buf(), guard)
        }

        /// An empty file at `rel`, with its folders.
        fn file(&self, rel: &str) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
            std::fs::write(&path, b"").expect("file");
            path
        }

        /// The environment of a user whose profile folders are all in the sandbox.
        fn env(&self) -> impl Fn(&str) -> Option<OsString> + '_ {
            |name: &str| {
                let sub = match name {
                    "LOCALAPPDATA" => "local",
                    "APPDATA" => "roaming",
                    "ProgramData" => "programdata",
                    "ProgramW6432" | "ProgramFiles" | "ProgramFiles(x86)" => "programfiles",
                    "USERPROFILE" => "home",
                    _ => return None,
                };
                Some(self.0.join(sub).into_os_string())
            }
        }
    }

    #[test]
    fn a_quicklook_folder_chosen_in_the_installer_is_found_through_its_shortcut() {
        let sb = Sandbox::new("menu");
        let none = || None;
        assert_eq!(
            find_quicklook_with(sb.env(), none, |_| panic!("no shortcut yet")),
            None
        );
        let exe = sb.file(r"D-Apps\QuickLook\QuickLook.exe");
        let link = sb.file(r"roaming\Microsoft\Windows\Start Menu\Programs\QuickLook.lnk");
        let target = |l: &Path| (l == link).then(|| exe.clone());
        assert_eq!(
            find_quicklook_with(sb.env(), none, target),
            Some(exe.clone())
        );
        // A shortcut to something else doesn't count.
        let other = sb.file(r"D-Apps\Other\Other.exe");
        assert_eq!(
            find_quicklook_with(sb.env(), none, |_| Some(other.clone())),
            None
        );
        // The default folder comes first.
        let default = sb.file(r"local\Programs\QuickLook\QuickLook.exe");
        assert_eq!(find_quicklook_with(sb.env(), none, target), Some(default));
    }

    #[test]
    fn quicklooks_setup_install_location_is_used() {
        let sb = Sandbox::new("arp");
        let exe = sb.file(r"Tools\QuickLook\QuickLook.exe");
        let dir = exe.parent().expect("dir").display().to_string();
        let no_link = |_: &Path| -> Option<PathBuf> { panic!("the uninstall entry was enough") };
        assert_eq!(
            find_quicklook_with(sb.env(), || Some(format!("\"{dir}\\\"")), no_link),
            Some(exe)
        );
    }
}
