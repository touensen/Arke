// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Going into archives (#515). An archive that is opened, by whichever way a file opens, becomes a
//! folder in Arke when the system has its own file manager for the type or nothing at all
//! (`Shell::opens_as_folder`), or Arke itself; a program the user chose for the type gets the file
//! instead, unless Settings has them all go in (#2069). "Open as a folder" in the menus goes in either way, and so does a path that leads
//! through the archive.
//!
//! What the default program is comes from the system, so it is asked on the thread the file would
//! have been handed over on: the UI thread only looks at the name.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::NavKind;
use arke_core::archive::Unchangeable;
use arke_core::archive_path::{ArchivePath, in_archive};
use gpui::Context;

use super::search_select::MAX_LOCATION_TABS;
use super::{AppEvent, Explorer, ExplorerEvent, spawn_thread};
use crate::shell::Shell;

/// Where an archive opens as a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnterIn {
    /// A new tab, in front or behind this one.
    Tab { activate: bool },
    /// The other side of the split.
    Split,
}

/// The archive at `path` as a folder, when its name says it is one Arke reads. `None` for any
/// other, and for one on a server or a phone, which can't be looked into.
pub(crate) fn as_folder(path: &Path) -> Option<PathBuf> {
    arke_core::archive::archive_kind(path.file_name()?.to_str()?)?;
    ArchivePath::new(path, "").map(|place| place.to_path())
}

/// Whether `typed`, which means `target`, is the path of an archive on the disk with a separator
/// behind it. By the name alone: a folder may be called like one.
pub(super) fn typed_as_folder(typed: &str, target: &Path) -> bool {
    arke_core::path::unquote(typed).ends_with(std::path::is_separator)
        && !in_archive(target)
        && as_folder(target).is_some()
}

/// Whether a file named `name` is a zip that may be changed, as far as its name tells.
pub(super) fn is_zip(name: &str) -> bool {
    Unchangeable::by_name(name).is_none()
}

/// The zip at `path` as the folder that takes what is dropped on it (#1490). `None` for any other
/// file, and for a zip that can't be changed where it is.
pub(crate) fn into_zip(path: &Path) -> Option<PathBuf> {
    as_folder(path).filter(|folder| super::facts::fixed_by_path(folder).is_none())
}

/// The place in an archive that the path `path` from outside Arke means: an archive file on the
/// disk, or a path through one (`C:\docs\pack.zip\photos`). `None` for any other. Reads the disk,
/// only for names an archive could have: not for the UI thread.
pub(crate) fn place_through(path: &Path) -> Option<PathBuf> {
    if arke_core::site::off_disk(path) {
        return None;
    }
    ArchivePath::find(&arke_core::RealFs, path).map(|place| place.to_path())
}

/// Whether `path` is a `.lnk` shortcut file, by its name.
pub(super) fn is_shortcut_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// The folder the shortcut `path` leads to, `None` for any other file or a shortcut to a file.
/// The one place that tells, for a double click and for every "in a new tab"; reads the shortcut,
/// so not for the UI thread.
pub(super) fn folder_shortcut_target(shell: &dyn Shell, path: &Path) -> Option<PathBuf> {
    if !is_shortcut_file(path) {
        return None;
    }
    shell
        .shortcut_target(path)
        .and_then(|(target, is_dir)| is_dir.then_some(target))
}

/// Whether opening the archive `path` goes into it rather than to a program. Background thread.
pub(crate) fn opens_here(shell: &dyn Shell, path: &Path) -> bool {
    crate::prefs::archives_as_folders()
        || shell.opens_as_folder(path)
        || shell.opens_with_arke(path)
}

impl Explorer {
    /// Ctrl+Enter, a middle click, "Open in new tab" and the like on files: the archives among
    /// them that Arke goes into, and the shortcuts to a folder (#875, resolved as opening one
    /// does), open where `how` says; nothing happens for the rest.
    pub(super) fn open_archives_in(&self, paths: &[PathBuf], how: EnterIn) {
        let candidates: Vec<PathBuf> = paths
            .iter()
            .filter(|path| as_folder(path).is_some() || is_shortcut_file(path))
            .take(MAX_LOCATION_TABS)
            .cloned()
            .collect();
        if candidates.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("archive-opens", move || {
            let folders: Vec<PathBuf> = candidates
                .into_iter()
                .filter_map(|path| match as_folder(&path) {
                    Some(folder) => opens_here(&*shell, &path).then_some(folder),
                    None => folder_shortcut_target(&*shell, &path),
                })
                .collect();
            if !folders.is_empty() {
                let _ = tx.send(AppEvent::EnterArchives { folders, how });
            }
        });
    }

    /// Opens `folders`, the tops of archives, in tabs or the other pane: as many tabs at once as
    /// "Open in new tab" opens for folders.
    pub(super) fn enter_archives(mut folders: Vec<PathBuf>, how: EnterIn, cx: &mut Context<Self>) {
        folders.truncate(MAX_LOCATION_TABS);
        match how {
            EnterIn::Tab { activate } if folders.len() == 1 => {
                for path in folders {
                    cx.emit(ExplorerEvent::OpenInNewTab { path, activate });
                }
            }
            EnterIn::Tab { .. } => {
                let folders = folders.into_iter().map(|path| (path, Vec::new()));
                cx.emit(ExplorerEvent::OpenLocations {
                    folders: folders.collect(),
                });
            }
            EnterIn::Split => {
                if let Some(path) = folders.into_iter().next() {
                    cx.emit(ExplorerEvent::OpenInSplit { path });
                }
            }
        }
    }

    /// "Open as a folder": into the archive here, or with several each in a tab of its own. Asks
    /// for no default program: the menu says what happens.
    pub(super) fn open_as_folder(&mut self, archives: &[PathBuf], cx: &mut Context<Self>) {
        let mut folders: Vec<PathBuf> =
            archives.iter().filter_map(|path| as_folder(path)).collect();
        if folders.len() > 1 {
            Self::enter_archives(folders, EnterIn::Tab { activate: true }, cx);
        } else if let Some(folder) = folders.pop() {
            self.navigate(folder, NavKind::New, cx);
        }
    }

    /// The location being opened turned out to be the archive `path`, which is `folder` as a
    /// folder. Goes into it or opens it as any other file, once it is known what opens it; the
    /// pane waits as for a listing meanwhile.
    pub(super) fn arrived_at_archive(&self, path: PathBuf, folder: PathBuf) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let generation = self.dir_service.current_gen();
        spawn_thread("archive-opens", move || {
            let here = opens_here(&*shell, &path);
            let _ = tx.send(AppEvent::ArchiveOpens {
                generation,
                path,
                folder: here.then_some(folder),
            });
        });
    }

    /// The answer to [`Self::arrived_at_archive`]: into `folder`, or `path` is a file like any.
    /// Too late when something else is being opened by now.
    pub(super) fn archive_opens(
        &mut self,
        generation: arke_core::Gen,
        path: PathBuf,
        folder: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.dir_service.current_gen() != generation {
            return;
        }
        match folder {
            Some(folder) => self.go_on_to(folder, cx),
            None => self.arrived_at_plain_file(path, cx),
        }
    }

    /// What is being opened is really at `place`: goes on there, in the same step of the history
    /// and with the same items to select.
    pub(super) fn go_on_to(&mut self, place: PathBuf, cx: &mut Context<Self>) {
        let (kind, select) = self
            .pending
            .as_ref()
            .map_or((NavKind::New, Vec::new()), |p| (p.kind, p.select.clone()));
        // A refresh that finds an archive where a folder was is a move like any other.
        let kind = if kind == NavKind::Refresh {
            NavKind::New
        } else {
            kind
        };
        self.go_to(place, kind, select, cx);
    }
}
