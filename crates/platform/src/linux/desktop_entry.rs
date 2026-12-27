// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's own desktop entry: the application menu shortcut (`applications/<id>.desktop` and its
//! icons in the user's data folder) and start at login (`autostart/<id>.desktop` in the user's
//! config folder), both as the XDG Desktop Entry, Icon Theme and Autostart specs have them. Plain
//! files in the user's home, nothing system wide.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use super::xdg;

/// Arke's application id: the desktop file's name (without `.desktop`), its icon's name, the
/// Wayland `app_id` and the X11 `WM_CLASS` of its windows, so the dock and the application menu
/// match a window to its entry.
pub use super::APP_ID;

/// The sizes of the icon installed, in pixels (square).
pub const ICON_SIZES: [u32; 3] = [48, 128, 256];

/// Arke's name in the application menu, the same in every language.
const NAME: &str = "Arke";

/// The words of the entry in one language. The app hands them in from its locale files, one
/// `Words` per language, the one without a `locale` first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    /// The locale suffix of the keys (`de` for `GenericName[de]`); empty for the keys without
    /// one.
    pub locale: String,
    /// What kind of program Arke is (`File Manager`).
    pub generic_name: String,
    /// What it does.
    pub comment: String,
    /// The new window action's name.
    pub new_window: String,
}

/// The `key` lines of `words`, one per language: `key=...`, then `key[de]=...` and so on.
fn localized(key: &str, words: &[Words], text: impl Fn(&Words) -> &str) -> Vec<String> {
    words
        .iter()
        .map(|w| {
            let text = value(text(w));
            if w.locale.is_empty() {
                format!("{key}={text}")
            } else {
                format!("{key}[{}]={text}", w.locale)
            }
        })
        .collect()
}

/// The argument that starts Arke in the background, without a window (start at login).
const BACKGROUND_ARG: &str = "--background";
/// The argument that opens a window of its own.
const NEW_WINDOW_ARG: &str = "--new-window";

/// The user's `$XDG_DATA_HOME` and `$XDG_CONFIG_HOME` the files go under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Homes {
    /// `~/.local/share`.
    pub data: PathBuf,
    /// `~/.config`.
    pub config: PathBuf,
}

impl Homes {
    /// The user's folders; `None` without a home.
    pub fn from_env() -> Option<Self> {
        Some(Self {
            data: xdg::data_home()?,
            config: xdg::config_home()?,
        })
    }

    /// `applications`, where the application menu looks for entries.
    pub fn applications(&self) -> PathBuf {
        self.data.join("applications")
    }

    /// The menu entry's file.
    pub fn menu_file(&self) -> PathBuf {
        self.applications().join(format!("{APP_ID}.desktop"))
    }

    /// The start at login entry's file.
    pub fn autostart_file(&self) -> PathBuf {
        self.config
            .join("autostart")
            .join(format!("{APP_ID}.desktop"))
    }

    /// The icon of `size` pixels.
    pub fn icon_file(&self, size: u32) -> PathBuf {
        self.data
            .join("icons")
            .join("hicolor")
            .join(format!("{size}x{size}"))
            .join("apps")
            .join(format!("{APP_ID}.png"))
    }
}

/// What starts Arke: the AppImage when it runs from one (its mount point changes at every
/// start), else the running program, without the ` (deleted)` the kernel appends to the path of
/// a file an update replaced.
pub fn launcher() -> io::Result<PathBuf> {
    if let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from)
        && image.is_absolute()
        && image.is_file()
    {
        return Ok(image);
    }
    let exe = std::env::current_exe()?;
    let text = exe.to_string_lossy();
    Ok(text
        .strip_suffix(" (deleted)")
        .map_or_else(|| exe.clone(), PathBuf::from))
}

/// One word of an `Exec` line: quoted when the Desktop Entry spec says it must be, with what it
/// reserves escaped, and `%` doubled so it isn't read as a field code.
fn exec_word(word: &str) -> String {
    const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
    let quoted = word.is_empty() || word.contains(|c: char| RESERVED.contains(c));
    let mut out = String::with_capacity(word.len() + 2);
    if quoted {
        out.push('"');
    }
    for c in word.chars() {
        match c {
            '%' => out.push_str("%%"),
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    if quoted {
        out.push('"');
    }
    out
}

/// `text` as a value of the file: backslash and the control characters it can't hold written as
/// the escapes the spec has for them. So a backslash the `Exec` quoting adds is doubled here.
fn value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

/// The `Exec` line: `exe` and `args`, each a word.
fn exec_line(exe: &Path, args: &[&str]) -> io::Result<String> {
    let exe = exe.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the program's path is not UTF-8",
        )
    })?;
    let mut line = exec_word(exe);
    for arg in args {
        line.push(' ');
        line.push_str(arg);
    }
    Ok(value(&line))
}

/// The application menu's entry for the program at `exe`, in the languages of `words`.
pub fn menu_entry(exe: &Path, words: &[Words]) -> io::Result<String> {
    let exec = exec_line(exe, &["%U"])?;
    let new_window = exec_line(exe, &[NEW_WINDOW_ARG, "%U"])?;
    let mut lines = vec![
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        "Version=1.5".to_owned(),
        format!("Name={NAME}"),
    ];
    lines.extend(localized("GenericName", words, |w| &w.generic_name));
    lines.extend(localized("Comment", words, |w| &w.comment));
    lines.extend([
        format!("Exec={exec}"),
        format!("Icon={APP_ID}"),
        "Terminal=false".to_owned(),
        "Categories=System;FileTools;FileManager;".to_owned(),
        "MimeType=inode/directory;".to_owned(),
        "StartupNotify=true".to_owned(),
        format!("StartupWMClass={APP_ID}"),
        "Actions=new-window;".to_owned(),
        String::new(),
        "[Desktop Action new-window]".to_owned(),
    ]);
    lines.extend(localized("Name", words, |w| &w.new_window));
    lines.push(format!("Exec={new_window}"));
    Ok(entry_text(&lines))
}

/// The lines of an entry as its file's text, each ending with a line break.
fn entry_text(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The start at login entry for the program at `exe`: it starts in the background, like the
/// shortcut in Windows' Startup folder. Its comment is in the languages of `words`.
pub fn autostart_entry(exe: &Path, words: &[Words]) -> io::Result<String> {
    let exec = exec_line(exe, &[BACKGROUND_ARG])?;
    let mut lines = vec![
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        format!("Name={NAME}"),
    ];
    lines.extend(localized("Comment", words, |w| &w.comment));
    lines.extend([
        format!("Exec={exec}"),
        format!("Icon={APP_ID}"),
        "Terminal=false".to_owned(),
        "X-GNOME-Autostart-enabled=true".to_owned(),
    ]);
    Ok(entry_text(&lines))
}

/// Writes `bytes` to `path` through a temporary file next to it, so a reader sees the old file
/// or the new one, never half of it. Nothing is written when the file is already these bytes.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder"))?;
    fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Deletes `path`; a file that isn't there is fine.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Puts the menu entry for `exe` and `icons` (size in pixels, PNG file) under `homes`, in the
/// languages of `words`, or takes them away.
pub fn write_menu_entry(
    homes: &Homes,
    on: bool,
    exe: &Path,
    icons: &[(u32, Vec<u8>)],
    words: &[Words],
) -> io::Result<()> {
    if !on {
        remove(&homes.menu_file())?;
        for size in ICON_SIZES {
            remove(&homes.icon_file(size))?;
        }
        return Ok(());
    }
    // Icons first: the entry never names one that isn't there yet.
    for (size, png) in icons {
        write_atomic(&homes.icon_file(*size), png)?;
    }
    write_atomic(&homes.menu_file(), menu_entry(exe, words)?.as_bytes())
}

/// Puts the start at login entry for `exe` under `homes`, in the languages of `words`, or takes
/// it away.
pub fn write_autostart(homes: &Homes, on: bool, exe: &Path, words: &[Words]) -> io::Result<()> {
    if on {
        write_atomic(
            &homes.autostart_file(),
            autostart_entry(exe, words)?.as_bytes(),
        )
    } else {
        remove(&homes.autostart_file())
    }
}

/// Adds or removes Arke's application menu entry and icons for the user, then asks
/// `update-desktop-database` to refresh the type to program index (best effort: desktops that
/// don't need it, or don't have it, work without). Slow: not for the UI thread.
pub fn set_menu_entry(on: bool, icons: &[(u32, Vec<u8>)], words: &[Words]) -> io::Result<()> {
    let homes = no_home(Homes::from_env())?;
    write_menu_entry(&homes, on, &launcher()?, icons, words)?;
    let applications = homes.applications();
    if applications.is_dir() {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&applications)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    Ok(())
}

/// Adds or removes Arke's start at login entry for the user. Slow: not for the UI thread.
pub fn set_autostart(on: bool, words: &[Words]) -> io::Result<()> {
    let homes = no_home(Homes::from_env())?;
    write_autostart(&homes, on, &launcher()?, words)
}

/// Whether the start at login entry is there and enabled.
pub fn autostart_enabled() -> bool {
    let Some(homes) = Homes::from_env() else {
        return false;
    };
    fs::read_to_string(homes.autostart_file()).is_ok_and(|text| {
        !text
            .lines()
            .any(|l| l.trim() == "X-GNOME-Autostart-enabled=false")
    })
}

fn no_home(homes: Option<Homes>) -> io::Result<Homes> {
    homes.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))
}

/// The PNG images of `sizes` pixels in the Windows icon `ico`, whichever of them it holds as PNG.
pub fn ico_pngs(ico: &[u8], sizes: &[u32]) -> Vec<(u32, Vec<u8>)> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let word = |at: usize| {
        ico.get(at..at + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    let dword = |at: usize| {
        ico.get(at..at + 4)
            .and_then(|b| usize::try_from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])).ok())
    };
    let mut found = Vec::new();
    let Some(count) = word(4) else {
        return found;
    };
    for i in 0..count {
        let entry = 6 + 16 * i;
        let Some(&w) = ico.get(entry) else { break };
        // 0 stands for 256.
        let side = if w == 0 { 256 } else { u32::from(w) };
        let (Some(len), Some(at)) = (dword(entry + 8), dword(entry + 12)) else {
            break;
        };
        let Some(data) = at.checked_add(len).and_then(|end| ico.get(at..end)) else {
            continue;
        };
        if sizes.contains(&side) && data.starts_with(PNG) {
            found.push((side, data.to_vec()));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn homes(root: &Path) -> Homes {
        Homes {
            data: root.join("share"),
            config: root.join("config"),
        }
    }

    #[test]
    fn paths_follow_the_specs() {
        let h = Homes {
            data: PathBuf::from("/h/.local/share"),
            config: PathBuf::from("/h/.config"),
        };
        assert_eq!(
            h.menu_file(),
            Path::new("/h/.local/share/applications/io.github.koimsurai.Arke.desktop")
        );
        assert_eq!(
            h.autostart_file(),
            Path::new("/h/.config/autostart/io.github.koimsurai.Arke.desktop")
        );
        assert_eq!(
            h.icon_file(128),
            Path::new("/h/.local/share/icons/hicolor/128x128/apps/io.github.koimsurai.Arke.png")
        );
    }

    #[test]
    fn exec_words_are_quoted_when_reserved_characters_need_it() {
        assert_eq!(exec_word("/usr/bin/arke"), "/usr/bin/arke");
        assert_eq!(exec_word("/opt/My Apps/arke"), "\"/opt/My Apps/arke\"");
        assert_eq!(exec_word("/a/it's"), "\"/a/it's\"");
        assert_eq!(exec_word("/a/\"q\""), "\"/a/\\\"q\\\"\"");
        assert_eq!(exec_word("/a/$HOME`x`"), "\"/a/\\$HOME\\`x\\`\"");
        // A percent sign is never a field code in a path.
        assert_eq!(exec_word("/a/100%"), "/a/100%%");
        assert_eq!(exec_word("/a b/100%"), "\"/a b/100%%\"");
        assert_eq!(exec_word(""), "\"\"");
    }

    #[test]
    fn the_file_doubles_the_backslashes_of_the_quoting() {
        let line = exec_line(Path::new("/a b/\"q\"/100%"), &["%U"]).unwrap();
        // Exec level: "/a b/\"q\"/100%%" %U; file level: each backslash twice.
        assert_eq!(line, "\"/a b/\\\\\"q\\\\\"/100%%\" %U");
        // A newline is quoted, and the file writes it as the escape \n.
        assert_eq!(exec_line(Path::new("/a\nb"), &[]).unwrap(), "\"/a\\nb\"");
    }

    /// English, and German with a backslash to escape.
    fn words() -> Vec<Words> {
        let words = |locale: &str, generic_name: &str, comment: &str, new_window: &str| Words {
            locale: locale.to_owned(),
            generic_name: generic_name.to_owned(),
            comment: comment.to_owned(),
            new_window: new_window.to_owned(),
        };
        vec![
            words("", "File Manager", "Browse files", "New Window"),
            words("de", "Dateimanager", "Dateien\\Ordner", "Neues Fenster"),
        ]
    }

    #[test]
    fn the_menu_entry_has_what_the_spec_asks() {
        let text = menu_entry(Path::new("/opt/Arke App/arke"), &words()).unwrap();
        assert!(text.starts_with("[Desktop Entry]\nType=Application\n"));
        assert!(text.contains("\nName=Arke\n"));
        assert!(text.contains("\nGenericName=File Manager\nGenericName[de]=Dateimanager\n"));
        assert!(text.contains("\nComment=Browse files\nComment[de]=Dateien\\\\Ordner\n"));
        assert!(text.contains("\nExec=\"/opt/Arke App/arke\" %U\n"));
        assert!(text.contains("\nIcon=io.github.koimsurai.Arke\n"));
        assert!(text.contains("\nTerminal=false\n"));
        assert!(text.contains("\nCategories=System;FileTools;FileManager;\n"));
        assert!(text.contains("\nMimeType=inode/directory;\n"));
        assert!(text.contains("\nStartupNotify=true\n"));
        assert!(text.contains("\nStartupWMClass=io.github.koimsurai.Arke\n"));
        assert!(text.contains("\nActions=new-window;\n"));
        assert!(text.contains("\n[Desktop Action new-window]\n"));
        assert!(text.contains("\nExec=\"/opt/Arke App/arke\" --new-window %U\n"));
        // The action's keys come after its header.
        let (main, action) = text.split_once("[Desktop Action new-window]").unwrap();
        assert!(!main.contains("--new-window"));
        assert!(action.contains("\nName=New Window\nName[de]=Neues Fenster\n"));
        assert!(!text.contains("--background"));
    }

    #[test]
    fn the_autostart_entry_starts_in_the_background() {
        let text = autostart_entry(Path::new("/usr/bin/arke"), &words()).unwrap();
        assert!(text.contains("\nName=Arke\nComment=Browse files\nComment[de]="));
        assert!(text.contains("\nExec=/usr/bin/arke --background\n"));
        assert!(text.contains("\nX-GNOME-Autostart-enabled=true\n"));
        assert!(text.contains("\nTerminal=false\n"));
        assert!(!text.contains("%U"));
    }

    #[test]
    fn a_path_that_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt as _;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/a/\xff"));
        assert!(menu_entry(path, &words()).is_err());
    }

    #[test]
    fn entries_are_written_and_taken_away() {
        let dir = tempfile::tempdir().unwrap();
        let h = homes(dir.path());
        let exe = Path::new("/usr/bin/arke");
        let icons = vec![(48, b"png48".to_vec()), (128, b"png128".to_vec())];
        write_menu_entry(&h, true, exe, &icons, &words()).unwrap();
        write_autostart(&h, true, exe, &words()).unwrap();
        assert!(h.menu_file().is_file());
        assert!(h.autostart_file().is_file());
        assert_eq!(fs::read(h.icon_file(48)).unwrap(), b"png48");
        assert_eq!(fs::read(h.icon_file(128)).unwrap(), b"png128");
        // No temporary file is left behind.
        let left: Vec<_> = fs::read_dir(h.applications())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 1);
        // Again changes nothing and fails nothing.
        write_menu_entry(&h, true, exe, &icons, &words()).unwrap();
        write_menu_entry(&h, false, exe, &[], &words()).unwrap();
        write_autostart(&h, false, exe, &words()).unwrap();
        assert!(!h.menu_file().exists());
        assert!(!h.autostart_file().exists());
        assert!(!h.icon_file(48).exists());
        assert!(!h.icon_file(128).exists());
        // Taking away what was never there is fine too.
        write_menu_entry(&h, false, exe, &[], &words()).unwrap();
        write_autostart(&h, false, exe, &words()).unwrap();
    }

    #[test]
    fn an_old_entry_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let h = homes(dir.path());
        write_menu_entry(&h, true, Path::new("/old/arke"), &[], &words()).unwrap();
        write_menu_entry(&h, true, Path::new("/new/arke"), &[], &words()).unwrap();
        let text = fs::read_to_string(h.menu_file()).unwrap();
        assert!(text.contains("Exec=/new/arke %U"));
        assert!(!text.contains("/old/arke"));
    }

    /// A script `name` in `dir` that can be run.
    fn script(dir: &Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The other way the entry and its icons get there: `install.sh`, which tells the icon theme's
    /// cache about them, once there and once gone. A desktop that started earlier reads only the
    /// cache, and showed a generic icon (#1704). Without a cache there is nothing to tell, and a
    /// tool that fails doesn't fail the install.
    #[test]
    fn the_installer_refreshes_an_icon_cache_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let icon = format!("icons/hicolor/48x48/apps/{APP_ID}.png");
        // A bundle with nothing in it but what the installer looks for.
        let app = root.join("bundle/arke.app");
        script(&app.join("bin"), "arke", "echo arke 0.0.0");
        for (file, text) in [
            (icon.clone(), "png"),
            (format!("applications/{APP_ID}.desktop"), "Exec=arke %U\n"),
        ] {
            let path = app.join("share").join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let tarball = root.join("arke.tar.gz");
        let packed = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(root.join("bundle"))
            .arg("arke.app")
            .status()
            .unwrap();
        assert!(packed.success());

        let home = root.join("home");
        let theme = home.join(".local/share/icons/hicolor");
        let calls = root.join("calls");
        // Writes down what it was asked and whether the icon was there, then fails.
        script(
            &root.join("tools"),
            "gtk-update-icon-cache",
            &format!(
                "[ -e \"$HOME/.local/share/{icon}\" ] && there=yes || there=no\n\
                 echo \"$* $there\" >>'{}'\nexit 1",
                calls.display()
            ),
        );
        let path = format!(
            "{}:{}",
            root.join("tools").display(),
            std::env::var("PATH").unwrap()
        );
        let run = |args: &[&str]| {
            let installer =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/linux/install.sh");
            let done = std::process::Command::new("sh")
                .arg(installer)
                .args(args)
                .env("HOME", &home)
                .env("PATH", &path)
                .env("ARKE_BUNDLE_PATH", &tarball)
                .env_remove("XDG_DATA_HOME")
                .output()
                .unwrap();
            assert!(done.status.success(), "install.sh {args:?}: {done:?}");
            fs::read_to_string(&calls).unwrap_or_default()
        };

        fs::create_dir_all(&home).unwrap();
        assert_eq!(run(&[]), "", "no cache, nothing to refresh");
        fs::write(theme.join("icon-theme.cache"), b"old").unwrap();
        let installed = format!("-f -t {} yes\n", theme.display());
        assert_eq!(run(&[]), installed);
        assert_eq!(
            run(&["--uninstall"]),
            format!("{installed}-f -t {} no\n", theme.display())
        );
    }

    fn ico(entries: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0];
        out.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
        let mut at = 6 + 16 * entries.len();
        for (w, data) in entries {
            out.extend_from_slice(&[*w, *w, 0, 0, 1, 0, 32, 0]);
            out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&u32::try_from(at).unwrap().to_le_bytes());
            at += data.len();
        }
        for (_, data) in entries {
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn png_images_are_taken_out_of_an_ico() {
        let a = b"\x89PNG\r\n\x1a\nA".as_slice();
        let b = b"\x89PNG\r\n\x1a\nBB".as_slice();
        let bmp = b"BM-not-a-png".as_slice();
        let data = ico(&[(16, a), (48, a), (0, b), (128, bmp)]);
        let found = ico_pngs(&data, &ICON_SIZES);
        assert_eq!(found, vec![(48, a.to_vec()), (256, b.to_vec())]);
        assert!(ico_pngs(b"", &ICON_SIZES).is_empty());
        // An entry that points outside the file is skipped.
        let mut broken = ico(&[(48, a)]);
        broken.truncate(broken.len() - 3);
        assert!(ico_pngs(&broken, &ICON_SIZES).is_empty());
    }
}
