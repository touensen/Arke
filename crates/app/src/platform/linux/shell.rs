// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! [`Shell`] on Linux: the freedesktop.org standards (places, mounts, apps, icons, the trash,
//! file managers' actions), the desktop's clipboard, and Arke's own file operations. What isn't
//! ported keeps the trait's defaults.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use arke_platform::linux::apps::{self, DesktopEntry};
use arke_platform::linux::desktop_entry;
use arke_platform::linux::file_actions::{self, Catalog, Launch, Probe};
use arke_platform::linux::file_manager;
use arke_platform::linux::mime::{self, MimeDb};
use arke_platform::linux::mounts::{self, Mount};
use arke_platform::linux::terminal::Terminal;
use arke_platform::linux::time::{LocalTime, local_time};
use arke_platform::linux::user_dirs::{UserDir, user_dir};
use parking_lot::Mutex;
use rust_i18n::t;

use crate::shell::{
    Access, ClipboardFiles, FileOp, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind,
    SettledOp, Shell, ShellError, ShellMenu, ShellMenuEntry, TypeApp, Undo, WallClock, WindowRef,
    open_groups, short_time_text,
};

/// The operating system's shell on Linux.
#[derive(Default)]
pub(crate) struct SystemShell;

/// `time` on the local clock; `None` before 1970 or out of the C library's range.
fn local(time: SystemTime) -> Option<LocalTime> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    local_time(i64::try_from(secs).ok()?)
}

const fn wall(t: LocalTime) -> WallClock {
    WallClock {
        year: t.year as i64,
        month: t.month,
        day: t.day,
        hour: t.hour,
        minute: t.minute,
    }
}

/// The words of Arke's desktop entries in each of its languages, English first as the keys
/// without a locale suffix.
fn entry_words() -> Vec<desktop_entry::Words> {
    let mut words: Vec<_> = crate::texts::locales()
        .map(|locale| desktop_entry::Words {
            // Desktop entries name languages the POSIX way: `zh_TW`, not `zh-TW`.
            locale: if locale == "en" {
                String::new()
            } else {
                locale.replace('-', "_")
            },
            generic_name: t!("settings.menu_entry_kind", locale = locale).into_owned(),
            comment: t!("settings.menu_entry_comment", locale = locale).into_owned(),
            new_window: t!("settings.menu_entry_new_window", locale = locale).into_owned(),
        })
        .collect();
    words.sort_by_key(|w| !w.locale.is_empty());
    words
}

/// `arke --desktop-entry`: prints Arke's application menu entry for the program on the `PATH`
/// (`Exec=arke`), in every language Arke has, and exits. The release tarball and the
/// distribution packages ship it (`packaging/linux/bundle.sh`), so it says what the entry Arke
/// writes itself says.
pub(crate) const DESKTOP_ENTRY_ARG: &str = "--desktop-entry";

/// What [`DESKTOP_ENTRY_ARG`] does.
pub(crate) fn print_desktop_entry() -> std::process::ExitCode {
    match desktop_entry::menu_entry(Path::new("arke"), &entry_words()) {
        Ok(text) => {
            crate::bench_index::console::stdout(&text);
            std::process::ExitCode::SUCCESS
        }
        Err(err) => {
            crate::bench_index::console::stderr(&format!("arke: {err}\n"));
            std::process::ExitCode::FAILURE
        }
    }
}

/// The home folder and the user's own folders that exist, as places.
fn folder_places(home: &Path) -> Vec<Place> {
    let label = home.file_name().map_or_else(
        || t!("place.profile").into_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut places = vec![Place {
        label,
        path: home.to_path_buf(),
        kind: PlaceKind::Folder(KnownFolder::Profile),
    }];
    let Some(config) = arke_platform::paths::roaming_root() else {
        return places;
    };
    let folders = [
        (UserDir::Desktop, "place.desktop", KnownFolder::Desktop),
        (UserDir::Download, "place.downloads", KnownFolder::Downloads),
        (
            UserDir::Documents,
            "place.documents",
            KnownFolder::Documents,
        ),
        (UserDir::Pictures, "place.pictures", KnownFolder::Pictures),
        (UserDir::Music, "place.music", KnownFolder::Music),
        (UserDir::Videos, "place.videos", KnownFolder::Videos),
    ];
    for (dir, label, known) in folders {
        // Only those there: a fresh account without `xdg-user-dirs` may have none.
        if let Some(path) = user_dir(dir, home, &config).filter(|p| p.is_dir()) {
            places.push(Place {
                label: t!(label).into_owned(),
                path,
                kind: PlaceKind::Folder(known),
            });
        }
    }
    places
}

/// The mounts the user browses, as drives: the file system's root first, then the rest in the
/// order they were mounted. A point mounted twice shows what is mounted last.
fn drive_places(all: &[Mount], home: &Path) -> Vec<Place> {
    let mut listed: Vec<&Mount> = Vec::new();
    for mount in all.iter().filter(|m| m.is_listed(home)) {
        listed.retain(|m| m.point != mount.point);
        listed.push(mount);
    }
    listed.sort_by_key(|m| m.point != Path::new("/"));
    listed
        .into_iter()
        .map(|mount| {
            let remote = mount.is_network();
            let label = if mount.point == Path::new("/") {
                t!("drive.root").into_owned()
            } else if remote {
                mount.source.clone()
            } else {
                mounts::device_label(&mount.source).unwrap_or_else(|| {
                    mount.point.file_name().map_or_else(
                        || t!("drive.local").into_owned(),
                        |n| n.to_string_lossy().into_owned(),
                    )
                })
            };
            // A share that doesn't answer would hold up the list, as on Windows.
            let space = (!remote).then(|| mounts::space(&mount.point)).flatten();
            Place {
                label,
                path: mount.point.clone(),
                kind: PlaceKind::Drive { remote, space },
            }
        })
        .collect()
}

/// The shares gvfs has mounted in `gvfs`, as network drives named as Windows' network locations
/// are (#2214). The mount table has gvfs's one mount for them all.
fn share_places(gvfs: &Path) -> Vec<Place> {
    arke_platform::linux::smb::shares(gvfs)
        .into_iter()
        .map(|share| Place {
            label: t!(
                "net.location_name",
                share = share.share,
                server = share.server
            )
            .into_owned(),
            path: share.folder,
            kind: PlaceKind::Drive {
                remote: true,
                space: None,
            },
        })
        .collect()
}

/// The type of file `path` is, and the app it opens with.
fn default_entry(path: &Path) -> Option<DesktopEntry> {
    let db = MimeDb::system();
    apps::default_for(db, &db.type_of(path))
}

fn no_app() -> ShellError {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        t!("error.no_app").into_owned(),
    )
    .into()
}

/// The command lines that open `files` with `entry`: in a terminal when it runs in one.
fn entry_lines(entry: &DesktopEntry, files: &[PathBuf]) -> Result<Vec<Vec<OsString>>, ShellError> {
    let lines = apps::command_lines(entry, files);
    if !entry.terminal {
        return Ok(lines);
    }
    let terminal = Terminal::find().ok_or_else(no_terminal)?;
    let dir = files
        .first()
        .and_then(|f| f.parent())
        .map_or_else(arke_platform::paths::home, Path::to_path_buf);
    Ok(lines.iter().map(|l| terminal.command(&dir, l)).collect())
}

fn no_terminal() -> ShellError {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        t!("error.no_terminal").into_owned(),
    )
    .into()
}

/// Opens `files` with `entry`, each command line started in the first file's folder.
fn open_with(entry: &DesktopEntry, files: &[PathBuf]) -> Result<(), ShellError> {
    let dir = files.first().and_then(|f| f.parent());
    for line in entry_lines(entry, files)? {
        launch(&line, dir, &[])?;
    }
    Ok(())
}

/// Hands `uri`, a place Arke doesn't show (`smb://server/share`, `network:///`, `recent:///`), to
/// the desktop's other file manager, the first that opens folders after Arke (GNOME Files, Dolphin,
/// Nemo...), as Windows hands such places to File Explorer. Whether one was started. Reads the
/// desktop's app lists: not on the UI thread.
pub(crate) fn open_in_other_file_manager(uri: &str) -> bool {
    let db = MimeDb::system();
    let Some(entry) = apps::all_for(db, "inode/directory")
        .into_iter()
        .find(|e| e.id != arke_platform::linux::DESKTOP_ID)
    else {
        log::info!("no other file manager to open {uri}");
        return false;
    };
    // A URI goes as it is: `%U` and `%u` take URIs, and the entry gets it whole.
    let started = entry_lines(&entry, &[PathBuf::from(uri)])
        .and_then(|lines| lines.iter().try_for_each(|line| launch(line, None, &[])));
    match started {
        Ok(()) => {
            log::info!("{uri} handed to {}", entry.id);
            true
        }
        Err(err) => {
            log::warn!("{uri} not handed to {}: {err}", entry.id);
            false
        }
    }
}

/// Puts the files Arke opened with `entry` on the desktop's recent files (`recently-used.xbel`),
/// as GNOME Files does for the files it opens, and as Windows lists the files File Explorer opens
/// in Recent items: GTK's file dialogs, the desktop's and Arke's Recent show them. Background
/// thread.
fn note_opened(entry: &DesktopEntry, files: &[PathBuf]) {
    let db = MimeDb::system();
    for path in files
        .iter()
        .filter(|p| records_as_recent(p, &std::env::temp_dir()))
    {
        if let Err(err) = arke_platform::linux::recent::add(path, &db.type_of(path), &entry.exec) {
            log::debug!("recent files: {} not added: {err}", path.display());
        }
    }
}

/// Whether opening `path` puts it on the recent files: not a folder, a launcher (`.desktop`, as
/// Windows leaves out shortcuts), or one of Arke's own temporary files in `temp` (downloaded remote
/// files, drops).
fn records_as_recent(path: &Path, temp: &Path) -> bool {
    let launcher = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"));
    let in_arke_temp = [crate::paths::APP_DIR, "Arke drops"]
        .iter()
        .any(|name| path.starts_with(temp.join(name)));
    !launcher && !in_arke_temp && !path.is_dir()
}

/// Starts the program `line` names with the rest as its arguments, in `dir`, with `env` added,
/// on its own: in a process group of its own (so it outlives Arke and doesn't get its signals),
/// reading and writing nothing of Arke's. Returns once it has started.
fn launch(
    line: &[OsString],
    dir: Option<&Path>,
    env: &[(String, OsString)],
) -> Result<(), ShellError> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    let (program, args) = line.split_first().ok_or_else(no_app)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        command.current_dir(dir);
    }
    let mut child = command.spawn()?;
    // Waited for on a thread of its own, so it doesn't stay a zombie while Arke runs.
    let reaper = std::thread::Builder::new()
        .name("launched".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(err) = reaper {
        log::warn!("cannot wait for a launched program: {err}");
    }
    Ok(())
}

/// `text` split into words as a shell does; an error when it has none or a quote doesn't close.
fn split_line(text: &str) -> Result<Vec<OsString>, ShellError> {
    let words = arke_platform::linux::system::split_command(text)
        .filter(|words| !words.is_empty())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a command line")
        })?;
    Ok(words)
}

// "More options": the actions other file managers add to their menus (`file_actions`).

/// The actions as read last; `None` until read once. A menu that opens is told from it whether
/// it has "More options" at all; reading the rows reads them again.
static ACTIONS: Mutex<Option<Arc<Catalog>>> = Mutex::new(None);
/// What the rows of each "More options" read and not yet let go would start: by session, each
/// row's programs by its id. The newest few only: an older one was let go without a word.
static SESSIONS: Mutex<Vec<(u64, Vec<Vec<Launch>>)>> = Mutex::new(Vec::new());
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
const KEPT_SESSIONS: usize = 8;

fn keep_session(session: u64, launches: Vec<Vec<Launch>>) {
    let mut sessions = SESSIONS.lock();
    sessions.push((session, launches));
    let extra = sessions.len().saturating_sub(KEPT_SESSIONS);
    sessions.drain(..extra);
}

/// The programs of `session`'s rows, let go of.
fn take_session(session: u64) -> Option<Vec<Vec<Launch>>> {
    let mut sessions = SESSIONS.lock();
    let at = sessions.iter().position(|(s, _)| *s == session)?;
    Some(sessions.remove(at).1)
}

/// Reads the actions again, and keeps them for the next menu's question.
fn read_actions() -> Arc<Catalog> {
    let catalog = Arc::new(Catalog::read());
    *ACTIONS.lock() = Some(Arc::clone(&catalog));
    catalog
}

/// Reads the actions and the type database on a thread of their own, once, so the first menu
/// can tell whether it has "More options".
fn read_actions_soon() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let started = std::thread::Builder::new()
        .name("file-actions".into())
        .spawn(|| {
            MimeDb::system();
            read_actions();
        });
    if let Err(err) = started {
        log::warn!("cannot read the file actions: {err}");
    }
}

/// What a menu for `paths` is for: the folder's empty space with `background`, else the items
/// in the first one's folder. `is_dir` tells a folder.
fn selection_parts(
    paths: &[(PathBuf, bool)],
    background: bool,
) -> Option<(Vec<file_actions::Item>, PathBuf)> {
    let (first, _) = paths.first()?;
    if background {
        return Some((Vec::new(), first.clone()));
    }
    let items = paths
        .iter()
        .map(|(path, is_dir)| file_actions::Item {
            path: path.clone(),
            is_dir: *is_dir,
        })
        .collect();
    Some((items, first.parent().unwrap_or(first).to_path_buf()))
}

/// An item's type and what it is a kind of; a file's type from its name alone with `by_name`
/// (one the name says nothing of may be text or not).
fn item_types(db: &MimeDb, item: &file_actions::Item, by_name: bool) -> Vec<String> {
    if item.is_dir {
        return vec![mime::DIRECTORY.to_owned()];
    }
    if !by_name {
        return db.lineage(&db.type_of(&item.path));
    }
    let name = item
        .path
        .file_name()
        .map_or_else(Default::default, |n| n.to_string_lossy());
    db.lineage(db.type_of_name(&name).unwrap_or(mime::PLAIN_TEXT))
}

/// The rows as the menu draws them, each action numbered by its place in `launches`.
fn shell_entries(
    entries: Vec<file_actions::Entry>,
    launches: &mut Vec<Vec<Launch>>,
) -> Vec<ShellMenuEntry> {
    entries
        .into_iter()
        .map(|entry| match entry {
            file_actions::Entry::Action {
                label,
                access,
                icon,
                launches: started,
            } => {
                let id = u32::try_from(launches.len()).unwrap_or(u32::MAX);
                let enabled = !started.is_empty();
                launches.push(started);
                ShellMenuEntry::Item {
                    id,
                    verb: None,
                    label,
                    access: access.map(|(key, at)| Access { key, at: Some(at) }),
                    enabled,
                    checked: false,
                    default: false,
                    icon: icon.as_deref().and_then(super::icons::action_icon),
                }
            }
            file_actions::Entry::Submenu { label, children } => ShellMenuEntry::Submenu {
                label,
                access: None,
                enabled: true,
                icon: None,
                children: shell_entries(children, launches),
                lazy: None,
            },
            file_actions::Entry::Separator => ShellMenuEntry::Separator,
        })
        .collect()
}

impl Shell for SystemShell {
    fn font_weights(&self, family: &str, _locale: &str) -> Vec<(u16, String)> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::linux::desktop::font_weights(family)
    }

    // Shared folders: gvfs mounts them (`gio mount`), as a desktop's "Connect to Server" does
    // (#1791, #2214).
    fn connects_smb(&self) -> bool {
        // Asked as the dialog and the path bar draw: `$PATH` is looked through once.
        static GIO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *GIO.get_or_init(arke_platform::linux::smb::can_mount)
    }

    fn mounts_smb(&self) -> bool {
        self.connects_smb()
    }

    fn smb_folder(&self, address: &str) -> Option<PathBuf> {
        let (server, share, below) = arke_core::net::smb_parts(address)?;
        let root = arke_platform::linux::gvfs_devices::gvfs_root();
        let mut folder = arke_platform::linux::smb::folder_of(&root, &server, &share)?;
        folder.extend(below);
        Some(folder)
    }

    fn net_connect(&self, request: &crate::shell::NetConnect) -> Result<Option<u32>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let (server, share, _) = request
            .share
            .to_str()
            .and_then(arke_core::net::smb_parts)
            .ok_or(ShellError::Unsupported)?;
        let credentials = request
            .credentials
            .as_ref()
            .map(|(user, password)| (user.as_str(), password.as_str()));
        let root = arke_platform::linux::gvfs_devices::gvfs_root();
        arke_platform::linux::smb::mount(&root, &server, &share, credentials)?;
        // gvfs keeps no password unless the keyring is asked to; nothing to report.
        Ok(None)
    }

    fn add_network_location(&self, share: &Path) -> Result<(), ShellError> {
        // A mounted share is listed under Network by itself.
        let _ = share;
        Ok(())
    }

    fn format_time(&self, time: SystemTime) -> String {
        local(time).map_or_default(|t| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                t.year, t.month, t.day, t.hour, t.minute
            )
        })
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        let (Some(then), Some(now)) = (local(time), local(SystemTime::now())) else {
            return String::new();
        };
        short_time_text(wall(then), wall(now), |_| None)
    }

    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        let t = local(time)?;
        Some([
            u16::try_from(t.year).ok()?,
            u16::try_from(t.month).ok()?,
            u16::try_from(t.day).ok()?,
            u16::try_from(t.hour).ok()?,
            u16::try_from(t.minute).ok()?,
            u16::try_from(t.second).ok()?,
        ])
    }

    fn load_places(&self) -> Vec<Place> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "load_places must not run on the UI thread"
        );
        // Read at start too, so the first menu knows whether it has "More options".
        read_actions_soon();
        let home = arke_platform::paths::home();
        let mut places = folder_places(&home);
        places.extend(drive_places(&mounts::mounts(), &home));
        places.extend(share_places(
            &arke_platform::linux::gvfs_devices::gvfs_root(),
        ));
        places
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        let all = mounts::mounts();
        roots
            .iter()
            // Never a share's: it can block.
            .filter(|root| mounts::mount_of(&all, root).is_some_and(|m| !m.is_network()))
            .filter_map(|root| Some((root.clone(), mounts::space(root)?)))
            .collect()
    }

    /// On a disk of this machine: not on a mount whose files are on another.
    fn is_local_disk(&self, path: &Path) -> bool {
        let all = mounts::mounts();
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        mounts::mount_of(&all, &real).is_some_and(|m| !m.is_network())
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open must not run on the UI thread"
        );
        // How long each step took, for the log line below, as on Windows: an open slow in one
        // folder only (#1059) shows whether it waited for the type and its program or the start.
        let started = std::time::Instant::now();
        let entry = default_entry(path).ok_or_else(no_app)?;
        let found = started.elapsed();
        let files = [path.to_path_buf()];
        let opened = open_with(&entry, &files);
        log::info!(
            "opened {}: program {}; type and program {} ms, start {} ms",
            path.display(),
            entry.id,
            found.as_millis(),
            started.elapsed().saturating_sub(found).as_millis(),
        );
        opened?;
        note_opened(&entry, &files);
        Ok(())
    }

    /// By the lookup [`Self::open`] goes by: the type's default app is Arke's desktop entry.
    fn opens_with_arke(&self, path: &Path) -> bool {
        default_entry(path).is_some_and(|e| e.id == arke_platform::linux::DESKTOP_ID)
    }

    /// No app for the type, or one that opens folders too: a file manager.
    fn opens_as_folder(&self, path: &Path) -> bool {
        default_entry(path).is_none_or(|e| e.mime_types.iter().any(|t| t == mime::DIRECTORY))
    }

    fn open_many(
        &self,
        paths: &[PathBuf],
        _sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        let db = MimeDb::system();
        let mut by_type: HashMap<String, Option<DesktopEntry>> = HashMap::new();
        let mut entry_of = |path: &Path| {
            let mime = db.type_of(path);
            by_type
                .entry(mime)
                .or_insert_with_key(|mime| apps::default_for(db, mime))
                .clone()
        };
        let entries: Vec<Option<DesktopEntry>> = paths.iter().map(|p| entry_of(p)).collect();
        let entry_at = |path: &Path| {
            paths
                .iter()
                .position(|p| p == path)
                .and_then(|i| entries[i].clone())
        };
        let mut failed = Vec::new();
        // One call per program and folder, as before. (On Windows one program gets the files of
        // several folders in one call, #1979.)
        let key = |p: &Path| entry_at(p).map(|e| (p.parent().map(Path::to_path_buf), e.id));
        for group in open_groups(paths, key) {
            let result = group
                .first()
                .and_then(|first| entry_at(first))
                .ok_or_else(no_app)
                .and_then(|entry| {
                    open_with(&entry, &group)?;
                    note_opened(&entry, &group);
                    Ok(())
                });
            if let Err(err) = result {
                // One error for the group, told for each of its files.
                let text = err.to_string();
                failed.extend(group.into_iter().map(|path| {
                    let error = std::io::Error::other(text.clone());
                    (path, ShellError::from(error))
                }));
            }
        }
        failed
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        default_entry(path).map(|e| e.name)
    }

    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<TypeApp> {
        let db = MimeDb::system();
        apps::all_for(db, &db.type_of(path))
            .into_iter()
            .map(|entry| TypeApp {
                icon: entry
                    .icon
                    .as_deref()
                    .and_then(|icon| super::icons::open_with_icon(icon, icon_px)),
                id: entry.id,
                name: entry.name,
            })
            .collect()
    }

    fn open_with_type_app(
        &self,
        path: &Path,
        id: &str,
        _sort: Option<arke_core::SortSpec>,
    ) -> Result<bool, ShellError> {
        let Some(entry) = apps::find(id) else {
            return Ok(false);
        };
        open_with(&entry, &[path.to_path_buf()])?;
        Ok(true)
    }

    /// The desktop's own app chooser (the portal's, as every program on it gets), which opens the
    /// file with the pick; closing it opens nothing and is no error.
    fn choose_app(&self, path: &Path, _owner: Option<WindowRef>) -> Result<(), ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::linux::open_with_chooser::choose_app(path)?;
        Ok(())
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        // A desktop entry dropped on: its app opens them.
        if program.extension().is_some_and(|e| e == "desktop") {
            let text = std::fs::read_to_string(program)?;
            let id = program
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            if let Some(entry) = apps::find(&id.unwrap_or_default())
                .filter(|e| e.path == program)
                .or_else(|| apps::parse_file(&text, program))
            {
                return open_with(&entry, files);
            }
        }
        let mut line = vec![program.as_os_str().to_owned()];
        line.extend(files.iter().map(|f| f.clone().into_os_string()));
        launch(&line, program.parent(), &[])
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        let terminal = Terminal::find().ok_or_else(no_terminal)?;
        launch(&terminal.command(dir, &[]), Some(dir), &[])
    }

    fn expand_env(&self, input: &str) -> String {
        let home = arke_platform::paths::home();
        arke_platform::linux::env::expand(
            input,
            |name| std::env::var(name).ok(),
            &home.to_string_lossy(),
        )
    }

    /// The trash of the freedesktop.org specification (`trash.rs`).
    fn has_recycle_bin(&self, path: &Path) -> bool {
        super::trash::has_bin(path)
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<crate::shell::RecycledItem>) -> bool,
    ) -> Result<usize, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        super::trash::list(found);
        Ok(0)
    }

    fn recycle_restore(
        &self,
        items: &[crate::shell::RecycledItem],
        _owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        super::trash::restore(items)
    }

    fn recycle_purge(
        &self,
        items: &[crate::shell::RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        super::trash::purge(items, progress)
    }

    /// Run by Arke itself (`file_ops.rs`): there is no system copy engine, and nothing asks.
    fn file_op(&self, op: &FileOp, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        super::file_ops::run(op, &Arc::default()).0
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        super::file_ops::run(op, &Arc::default())
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        super::file_ops::run(op, progress)
    }

    fn file_op_settled(
        &self,
        op: &SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        super::file_ops::run_settled(op, progress)
    }

    /// Through polkit's `pkexec` (`admin.rs`), on this machine's own disks.
    fn can_elevate(&self, paths: &[PathBuf]) -> bool {
        super::admin::can_elevate(paths)
    }

    /// A folder has one permission for all that is made in it.
    fn refuses_new(&self, folder: &Path, _files: bool, _folders: bool) -> Option<std::io::Error> {
        arke_platform::linux::admin::refuses_new(folder)
    }

    /// Arke's own program as root, started by `pkexec`, runs it with the same engine
    /// (`admin.rs`).
    fn file_op_elevated(
        &self,
        op: &SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        super::admin::run(op, progress)
    }

    fn undo(&self, undo: &Undo, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        super::file_ops::undo(undo, &Arc::default())
    }

    fn undo_tracked(
        &self,
        undo: &Undo,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        super::file_ops::undo(undo, progress)
    }

    // Dragging files out to other programs (`drag_out.rs`).

    fn start_drag_out(
        &self,
        paths: &[PathBuf],
        offers: crate::shell::DragOffers,
        after_lost_press: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<flume::Receiver<crate::shell::DragOutEnd>> {
        super::drag_out::start(paths, offers, after_lost_press, window, cx)
    }

    // The desktop's clipboard (`clipboard.rs`).

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        super::clipboard::set_files(files)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        super::clipboard::files()
    }

    fn clear_clipboard_if(&self, seq: u32) {
        super::clipboard::clear_if(seq);
    }

    fn clipboard_seq(&self) -> u32 {
        super::clipboard::seq()
    }

    fn clipboard_has_files(&self) -> bool {
        super::clipboard::has_files()
    }

    fn clipboard_has_data(&self) -> bool {
        super::clipboard::has_data()
    }

    fn clipboard_data(&self) -> Result<Option<crate::shell::ClipboardData>, ShellError> {
        super::clipboard::data()
    }

    /// On a block device of this machine that isn't removable (not a share, a RAM file system, a
    /// stick). Global search indexes these: its walk stays on one file system per root.
    fn is_fixed_disk(&self, path: &Path) -> bool {
        arke_platform::linux::disks::is_fixed_disk(path)
    }

    /// Whether `path` is on a disk that doesn't spin (`/sys/dev/block/.../queue/rotational`).
    fn solid_state(&self, path: &Path) -> bool {
        arke_platform::linux::disks::solid_state(path)
    }

    /// The volume's label (`/dev/disk/by-label`), file system type and block size.
    fn volume_info(&self, root: &Path) -> Option<crate::shell::VolumeInfo> {
        arke_platform::linux::disks::volume(root)
    }

    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        super::icons::file_icon(path, size)
    }

    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        super::icons::type_icon(ext, px)
    }

    fn system_icon(
        &self,
        of: &crate::shell::SystemIcon,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        super::icons::system_icon(of, px)
    }

    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        super::icons::icon_resource(path, index, px)
    }

    /// A video's frame, and what the desktop's other thumbnailers make (fonts, documents...):
    /// from the shared thumbnail cache, else made by the thumbnailer and kept there
    /// (`thumbnailer.rs`). Never an error: without a thumbnailer the file has no thumbnail.
    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        Ok(arke_platform::linux::thumbnailer::thumbnail(path, max_side).picture())
    }

    /// The desktop's PDF thumbnailer's, else the first page from poppler's tools (`pdf.rs`).
    fn pdf_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        Ok(arke_platform::linux::pdf::thumbnail(path, max_side))
    }

    /// With poppler's `pdftoppm` when it is installed (`pdf.rs`); unsupported without it.
    fn render_pdf(
        &self,
        path: &Path,
        page: u32,
        max: (u32, u32),
    ) -> Result<crate::shell::PdfRender, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::linux::pdf::render_page(path, page, max).map_err(ShellError::from)
    }

    /// From FFmpeg's `ffprobe` when it is installed (`ffprobe.rs`); nothing known without it.
    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        Ok(arke_platform::linux::ffprobe::media_details(path))
    }

    fn kept_tags(&self, path: &Path) -> Vec<crate::shell::Mark> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::linux::tag_mark::read(path)
    }

    fn keep_tags(&self, path: &Path, now: &[crate::shell::Mark], ours: &dyn Fn(&str) -> bool) {
        debug_assert!(!arke_core::fs::is_ui_thread());
        if let Err(err) = arke_platform::linux::tag_mark::write(path, now, ours) {
            log::debug!("tags aren't kept with the item itself: {err}");
        }
    }

    fn file_id(&self, path: &Path) -> Option<crate::shell::FileId> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        arke_platform::linux::tag_mark::file_id(path)
    }

    fn locate(&self, id: crate::shell::FileId, last: &Path) -> crate::shell::Whereabouts {
        arke_platform::linux::tag_mark::locate(id, last)
    }

    /// In `arke-video-host`, GStreamer's player in a process of its own (`video_host.rs`), when
    /// it is installed next to Arke and no host found GStreamer missing; otherwise Quick Look
    /// shows the poster frame. Reads no file but the first time.
    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        crate::video_host::available().then(|| crate::video_host::open(path, 0, max))
    }

    /// What KDE's service menus, Nemo's actions and GNOME Files' scripts have for the items.
    /// Commands that show only with Shift held are Windows': `extended` changes nothing.
    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        _extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "shell_menu must not run on the UI thread"
        );
        let catalog = read_actions();
        let db = MimeDb::system();
        let paths: Vec<(PathBuf, bool)> = paths.iter().map(|p| (p.clone(), p.is_dir())).collect();
        let Some((items, folder)) = selection_parts(&paths, background) else {
            return Ok(ShellMenu::default());
        };
        let selection = file_actions::Selection {
            items: &items,
            folder: &folder,
        };
        let rows = catalog.menu(
            &selection,
            &|item| item_types(db, item, false),
            Probe::Ask,
            &t!("menu.scripts"),
        );
        let mut launches = Vec::new();
        let entries = shell_entries(rows, &mut launches);
        let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        keep_session(session, launches);
        Ok(ShellMenu {
            session,
            entries,
            partial: false,
            filling: Vec::new(),
        })
    }

    /// Told from the actions read last, matched by the items' names; before they are read,
    /// they are asked for and the row is kept.
    fn has_shell_menu(&self, items: &[(PathBuf, bool)], background: bool) -> bool {
        let catalog = ACTIONS.lock().clone();
        let (Some(catalog), Some(db)) = (catalog, MimeDb::system_if_read()) else {
            read_actions_soon();
            return true;
        };
        if catalog.is_empty() {
            return false;
        }
        let Some((items, folder)) = selection_parts(items, background) else {
            return false;
        };
        let selection = file_actions::Selection {
            items: &items,
            folder: &folder,
        };
        !catalog
            .menu(
                &selection,
                &|item| item_types(db, item, true),
                Probe::Assume,
                "",
            )
            .is_empty()
    }

    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        let started = take_session(session)
            .and_then(|mut rows| {
                let id = usize::try_from(id).ok()?;
                (id < rows.len()).then(|| rows.swap_remove(id))
            })
            .ok_or_else(no_app)?;
        for program in started {
            let line = if program.terminal {
                Terminal::find()
                    .ok_or_else(no_terminal)?
                    .command(&program.dir, &program.line)
            } else {
                program.line
            };
            launch(&line, Some(&program.dir), &program.env)?;
        }
        Ok(())
    }

    fn release_shell_menu(&self, session: u64) {
        SESSIONS.lock().retain(|(s, _)| *s != session);
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        super::clipboard::set_text(text)
    }

    /// In the desktop's file manager, over its bus interface; without one, or when that is Arke
    /// ("Open folders in Arke", `takeover.rs`), the folder opened with the app that opens folders
    /// (not Arke itself).
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        if super::takeover::file_manager_is_arke() {
            log::info!("the bus's file manager is Arke: the folder opens with another app");
        } else {
            let asked = if select {
                file_manager::show_items(&[path.to_path_buf()])
            } else {
                file_manager::show_folders(&[path.to_path_buf()])
            };
            let Err(err) = asked else {
                return Ok(());
            };
            log::info!("no file manager on the bus: {err}");
        }
        let folder = if select {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let own = std::env::current_exe().ok();
        let entry = apps::all_for(MimeDb::system(), mime::DIRECTORY)
            .into_iter()
            .filter(|e| e.id != arke_platform::linux::DESKTOP_ID)
            .find(|e| {
                let program = apps::command_lines(e, &[folder.to_path_buf()])
                    .first()
                    .and_then(|l| l.first())
                    .and_then(|p| apps::find_program(&p.to_string_lossy()));
                own.is_none() || program.and_then(|p| std::fs::canonicalize(p).ok()) != own
            })
            .ok_or_else(no_app)?;
        open_with(&entry, &[folder.to_path_buf()])
    }

    /// In the user's terminal, in `dir`: the path bar's `htop`, `bash`, `code .`. A GUI program
    /// started this way gets a terminal around it that closes with it.
    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_in must not run on the UI thread"
        );
        let mut line = split_line(command_line)?;
        let program = line[0].to_string_lossy().into_owned();
        // A relative path is the folder's, not the process's.
        let found = if program.contains('/') && !Path::new(&program).is_absolute() {
            dir.join(&program)
        } else {
            PathBuf::from(&program)
        };
        let found = apps::find_program(&found.to_string_lossy()).ok_or_else(|| {
            ShellError::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                program.clone(),
            ))
        })?;
        line[0] = found.into_os_string();
        let terminal = Terminal::find().ok_or_else(no_terminal)?;
        launch(&terminal.command(dir, &line), Some(dir), &[])
    }

    /// Directly, never through a shell: `args` is split into words as a shell would.
    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_program must not run on the UI thread"
        );
        let mut line = vec![program.as_os_str().to_owned()];
        if !args.is_empty() {
            line.extend(split_line(&args.to_string_lossy())?);
        }
        launch(&line, None, &[])
    }

    /// As [`Self::run_program`], in `dir`; a name is looked up on `PATH`.
    fn run_command(
        &self,
        program: &Path,
        args: &std::ffi::OsStr,
        dir: &Path,
    ) -> Result<(), ShellError> {
        let name = program.to_string_lossy();
        let found = apps::find_program(&name).ok_or_else(|| {
            ShellError::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                name.clone().into_owned(),
            ))
        })?;
        let mut line = vec![found.into_os_string()];
        if !args.is_empty() {
            line.extend(split_line(&args.to_string_lossy())?);
        }
        launch(&line, Some(dir), &[])
    }

    /// Last access time (`statx`) and the space on disk (`stx_blocks`).
    fn file_details(&self, path: &Path) -> crate::shell::FileDetails {
        arke_platform::linux::file_details::details(path)
    }

    /// The folders bookmarked in the file manager's sidebar (GTK's bookmarks), local ones only.
    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        let config = arke_platform::paths::roaming_root()?;
        arke_platform::linux::bookmarks::pinned(&config, &arke_platform::paths::home())
    }

    /// Read-only is the write permission; hidden, system and archive have no place in a Unix
    /// file's mode, so they succeed without changing anything.
    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        Ok(arke_platform::linux::file_details::set_attributes(
            paths, set, clear,
        )?)
    }

    /// The files in the user's Templates folder, one type each.
    fn new_file_types(&self) -> crate::shell::NewTypes {
        let home = arke_platform::paths::home();
        let dir = arke_platform::paths::roaming_root()
            .and_then(|config| arke_platform::linux::templates::templates_dir(&home, &config));
        arke_platform::linux::templates::types(dir.as_deref())
    }

    fn fill_new_file(&self, path: &Path, fill: &crate::shell::NewFill) -> Result<(), ShellError> {
        Ok(arke_platform::linux::templates::fill(path, fill)?)
    }

    /// Symbolic links named "Link to X", as file managers make them.
    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        Ok(arke_platform::linux::links::create_links(
            sources,
            dest,
            |name| t!("dnd.link_name", name = name).into_owned(),
        )?)
    }

    /// A symbolic link's target, or the URL of a `.desktop` file of `Type=Link`.
    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        arke_platform::linux::links::shortcut_target(path)
    }

    fn recent_files_enabled(&self) -> bool {
        arke_platform::linux::recent::enabled()
    }

    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        arke_platform::linux::recent::files(limit)
            .into_iter()
            .map(|r| crate::home::RecentFile {
                path: r.path,
                used: r.used,
            })
            .collect()
    }

    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        Ok(arke_platform::linux::recent::remove(path)?)
    }

    /// The drive's name from UDisks2, so two partitions of one disk queue together.
    fn drive_key(&self, path: &Path) -> String {
        arke_platform::linux::udisks::drive_key(path).unwrap_or_default()
    }

    fn is_ejectable(&self, root: &Path) -> bool {
        arke_platform::linux::udisks::is_ejectable(root)
    }

    fn is_optical(&self, root: &Path) -> bool {
        arke_platform::linux::udisks::is_optical(root)
    }

    fn disc_media(&self, root: &Path) -> crate::shell::DiscMedia {
        arke_platform::linux::udisks::disc_media(root)
    }

    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        Ok(arke_platform::linux::udisks::eject(root)?)
    }

    /// The desktop's own "Open" dialog, through the XDG desktop portal.
    fn pick_file(
        &self,
        request: &crate::shell::PickRequest,
        _owner: Option<WindowRef>,
    ) -> Result<Option<PathBuf>, ShellError> {
        Ok(arke_platform::linux::file_chooser::pick(
            &arke_platform::linux::file_chooser::Request {
                folders: request.folders,
                title: &request.title,
                filter_name: &request.filter_name,
                patterns: &request.patterns,
                folder: request.folder.as_deref(),
            },
        )?)
    }

    /// UTF-8, or the character set of the user's locale when it names another (Big5, EUC-JP...).
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        arke_platform::linux::system::decode_ansi(bytes)
    }

    /// Start at login: an entry in the user's autostart folder that starts Arke in the
    /// background.
    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "set_autostart must not run on the UI thread"
        );
        Ok(desktop_entry::set_autostart(on, &entry_words())?)
    }

    /// Arke in the application menu: its desktop entry and icon in the user's data folder.
    fn set_start_menu(&self, on: bool) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "set_start_menu must not run on the UI thread"
        );
        // The icons are the Windows icon's PNG images; none to remove.
        let icons = if on {
            desktop_entry::ico_pngs(
                include_bytes!("../../../assets/brand/arke.ico"),
                &desktop_entry::ICON_SIZES,
            )
        } else {
            Vec::new()
        };
        Ok(desktop_entry::set_menu_entry(on, &icons, &entry_words())?)
    }

    /// What the dock and the application menu know Arke's windows by.
    fn taskbar_app_id(&self) -> Option<String> {
        Some(desktop_entry::APP_ID.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::records_as_recent;

    #[test]
    fn opened_files_but_not_launchers_folders_or_arke_s_own_go_on_the_recent_files() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path();
        let file = temp.join("notes.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(records_as_recent(&file, temp));
        assert!(!records_as_recent(temp, temp), "a folder");
        assert!(!records_as_recent(Path::new("/home/me/app.desktop"), temp));
        let remote = temp.join(crate::paths::APP_DIR).join("remote/host/a.txt");
        assert!(!records_as_recent(&remote, temp));
        assert!(!records_as_recent(&temp.join("Arke drops/1/a.txt"), temp));
    }
}
