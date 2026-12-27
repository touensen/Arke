// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's terminal, and how to start it in a folder or running a program: each terminal
//! takes these its own way.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A terminal found on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    program: PathBuf,
    style: Style,
}

/// How a terminal is told its folder and the program to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Style {
    /// Its folder: the argument that comes before it (`--working-directory=`, or `--workdir` as
    /// its own word when the text ends with a space); `None` when it starts in the current one.
    dir: Option<&'static str>,
    /// What comes before the program to run (`--`, `-e`); nothing when the program follows.
    run: Option<&'static str>,
}

/// Terminals by program name, the order the desktops' own come in when none says otherwise.
const KNOWN: [(&str, Style); 14] = [
    ("xdg-terminal-exec", style(Some("--dir="), None)),
    ("ptyxis", style(Some("--working-directory="), Some("--"))),
    ("kgx", style(Some("--working-directory="), Some("-e"))),
    (
        "gnome-terminal",
        style(Some("--working-directory="), Some("--")),
    ),
    ("konsole", style(Some("--workdir "), Some("-e"))),
    (
        "xfce4-terminal",
        style(Some("--working-directory="), Some("-x")),
    ),
    (
        "mate-terminal",
        style(Some("--working-directory="), Some("-x")),
    ),
    (
        "lxterminal",
        style(Some("--working-directory="), Some("-e")),
    ),
    ("x-terminal-emulator", style(None, Some("-e"))),
    ("kitty", style(Some("--directory="), None)),
    ("alacritty", style(Some("--working-directory "), Some("-e"))),
    ("foot", style(Some("--working-directory="), None)),
    ("wezterm", style(Some("start --cwd "), Some("--"))),
    ("xterm", style(None, Some("-e"))),
];

const fn style(dir: Option<&'static str>, run: Option<&'static str>) -> Style {
    Style { dir, run }
}

impl Terminal {
    /// The user's terminal: `$TERMINAL`, `xdg-terminal-exec` (the coming standard), the
    /// desktop's own, the Debian family's `x-terminal-emulator`, then any known one installed.
    pub fn find() -> Option<Self> {
        let named = |name: &str| {
            let program = super::apps::find_program(name)?;
            let file = Path::new(name).file_name()?.to_str()?;
            // An unknown terminal gets the flag nearly all of them take.
            let style = KNOWN
                .iter()
                .find(|(n, _)| *n == file)
                .map_or(style(None, Some("-e")), |k| k.1);
            Some(Self { program, style })
        };
        if let Some(terminal) = std::env::var("TERMINAL").ok().and_then(|t| named(t.trim())) {
            return Some(terminal);
        }
        let desktops = super::xdg::current_desktops();
        let own: &[&str] = if desktops.iter().any(|d| d == "kde") {
            &["konsole"]
        } else if desktops.iter().any(|d| d == "xfce") {
            &["xfce4-terminal"]
        } else if desktops.iter().any(|d| d == "mate") {
            &["mate-terminal"]
        } else if desktops.iter().any(|d| d == "lxqt" || d == "lxde") {
            &["qterminal", "lxterminal"]
        } else {
            &["ptyxis", "kgx", "gnome-terminal"]
        };
        ["xdg-terminal-exec"]
            .iter()
            .chain(own)
            .chain(["x-terminal-emulator"].iter())
            .chain(KNOWN.iter().map(|(n, _)| n))
            .find_map(|n| named(n))
    }

    /// The command line that opens a terminal in `dir`, running `program` when there is one
    /// (else the user's shell). Start it in `dir` too: terminals without a folder flag go by
    /// that.
    pub fn command(&self, dir: &Path, program: &[OsString]) -> Vec<OsString> {
        let mut line = vec![self.program.clone().into_os_string()];
        if let Some(flag) = self.style.dir {
            // `start --cwd `: words, then the folder on its own.
            if let Some(words) = flag.strip_suffix(' ') {
                line.extend(words.split(' ').map(OsString::from));
                line.push(dir.as_os_str().to_owned());
            } else {
                let mut arg = OsString::from(flag);
                arg.push(dir.as_os_str());
                line.push(arg);
            }
        }
        if !program.is_empty() {
            if let Some(run) = self.style.run {
                line.push(run.into());
            }
            line.extend(program.iter().cloned());
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{KNOWN, Terminal};

    fn terminal(name: &str) -> Terminal {
        let style = KNOWN.iter().find(|(n, _)| *n == name).unwrap().1;
        Terminal {
            program: PathBuf::from("/usr/bin").join(name),
            style,
        }
    }

    fn line(name: &str, program: &[&str]) -> Vec<String> {
        let program: Vec<OsString> = program.iter().map(OsString::from).collect();
        terminal(name)
            .command(Path::new("/home/me/a b"), &program)
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect()
    }

    #[test]
    fn each_terminal_is_told_its_way() {
        assert_eq!(
            line("gnome-terminal", &["vim", "x"]),
            [
                "/usr/bin/gnome-terminal",
                "--working-directory=/home/me/a b",
                "--",
                "vim",
                "x"
            ]
        );
        assert_eq!(
            line("konsole", &[]),
            ["/usr/bin/konsole", "--workdir", "/home/me/a b"]
        );
        assert_eq!(
            line("wezterm", &["htop"]),
            [
                "/usr/bin/wezterm",
                "start",
                "--cwd",
                "/home/me/a b",
                "--",
                "htop"
            ]
        );
        assert_eq!(
            line("kitty", &["htop"]),
            ["/usr/bin/kitty", "--directory=/home/me/a b", "htop"]
        );
        assert_eq!(line("xterm", &["htop"]), ["/usr/bin/xterm", "-e", "htop"]);
    }
}
