// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows Terminal: where it is started from, and its command line. It splits its arguments into
//! commands at each `;`, also inside quotes: for a folder called `a;b` it would open `a` and run
//! `b` beside it. `\;` is a plain semicolon to it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Where `program` is to be started from when it is Windows Terminal's name alone (`wt`): its app
/// execution alias, when that is there (it can be off in Settings). Starting it by name, the shell
/// takes an "App Paths" entry first, and one that names the program inside its package starts
/// nothing and says nothing (#2464).
pub fn alias(program: &Path) -> Option<PathBuf> {
    alias_in(program, Path::new(&std::env::var_os("LOCALAPPDATA")?))
}

/// [`alias`] with `%LOCALAPPDATA%` at `local`.
fn alias_in(program: &Path, local: &Path) -> Option<PathBuf> {
    let name = program.to_str()?;
    if !(name.eq_ignore_ascii_case("wt") || name.eq_ignore_ascii_case("wt.exe")) {
        return None;
    }
    let alias = local.join("Microsoft").join("WindowsApps").join("wt.exe");
    // The alias is a reparse point of a kind that can't be followed: asked about itself.
    alias.symlink_metadata().is_ok().then_some(alias)
}

/// The names Windows Terminal is started by, without `.exe`: its alias and its own.
const NAMES: [&str; 2] = ["wt", "windowsterminal"];

/// Whether `program`, a path or a name alone, is Windows Terminal.
fn is_windows_terminal(program: &Path) -> bool {
    let program = program.to_string_lossy().to_ascii_lowercase();
    let name = program.rsplit(['\\', '/']).next().unwrap_or_default();
    // Elsewhere these names are other programs', which take a backslash for one.
    cfg!(windows) && NAMES.contains(&name.strip_suffix(".exe").unwrap_or(name))
}

/// `text` for Windows Terminal's command line, with every `;` in it one of the text.
pub fn escaped(text: &str) -> String {
    text.replace(';', "\\;")
}

/// `text`, one or more paths as they are written on a command line, for `program`: as it is, but
/// [`escaped`] when that is Windows Terminal. What the user wrote around the paths doesn't go
/// through here: a `;` there is theirs.
pub fn argument(program: &Path, text: OsString) -> OsString {
    if text.as_encoded_bytes().contains(&b';') && is_windows_terminal(program) {
        escaped(&text.to_string_lossy()).into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2464: the name alone is started from the alias, so that an "App Paths" entry can't take
    /// it elsewhere; a path the user wrote, another program and a missing alias are left alone.
    #[test]
    fn windows_terminals_name_is_started_from_its_alias() {
        let local = std::env::temp_dir().join(format!("arke-wt-alias-{}", std::process::id()));
        let apps = local.join("Microsoft").join("WindowsApps");
        std::fs::create_dir_all(&apps).unwrap();
        assert_eq!(alias_in(Path::new("wt"), &local), None);
        std::fs::write(apps.join("wt.exe"), "").unwrap();
        for name in ["wt", "WT.exe"] {
            let found = alias_in(Path::new(name), &local);
            assert_eq!(found, Some(apps.join("wt.exe")), "{name}");
        }
        for other in ["code", "wt.cmd", r"C:\tools\wt.exe"] {
            assert_eq!(alias_in(Path::new(other), &local), None, "{other}");
        }
        std::fs::remove_dir_all(&local).unwrap();
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows' terminal")]
    fn only_windows_terminal_gets_its_semicolons_escaped() {
        let given = |program: &str| argument(Path::new(program), r#""C:\a;b c;d""#.into());
        for program in [
            "wt",
            "WT.exe",
            "WindowsTerminal.exe",
            r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\wt.exe",
        ] {
            assert_eq!(given(program), r#""C:\a\;b c\;d""#, "{program}");
        }
        for program in ["wtf", "wt.cmd", r"C:\wt\code.exe", ""] {
            assert_eq!(given(program), r#""C:\a;b c;d""#, "{program}");
        }
    }
}
