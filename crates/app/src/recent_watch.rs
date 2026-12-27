// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows' recent items change when a program opens a file or File Explorer pins a folder, not
//! when Arke's window is activated: the Recent folder (the recent files' shortcuts, which Home
//! lists) and Quick Access's pins (which join the favorites, `quick_access.rs`) are watched, so
//! coming back to Arke reads them again only when they changed, not at every Alt+Tab.
//!
//! Until the watch is up, or where there is none (no such folder, a watch that couldn't start),
//! they are read at every activation, as before.

use std::ffi::OsString;
use std::sync::Arc;

use arke_core::fs::WatchEvent;
use gpui::{App, Global};

use crate::explorer::Services;

/// What the watch saw, and what was read since.
#[derive(Default)]
struct RecentWatch {
    /// [`start`] ran once.
    started: bool,
    /// The Recent folder is watched: [`Self::files`] counts its changes.
    files_watched: bool,
    /// Quick Access's pins are watched: [`Self::pins`] counts their changes.
    pins_watched: bool,
    files: u64,
    pins: u64,
    /// [`Self::pins`] when they were last read.
    pins_read: Option<u64>,
    /// Dropping them ends the watches.
    _watches: Vec<Box<dyn Send>>,
}

impl Global for RecentWatch {}

/// What changed.
#[derive(Clone, Copy)]
enum Changed {
    Files,
    Pins,
}

/// Starts watching the recent items, once per app, on a thread of its own (the folders are asked
/// of the system and opened there).
pub(crate) fn start(services: &Services, cx: &mut App) {
    let watch = cx.default_global::<RecentWatch>();
    if watch.started {
        return;
    }
    watch.started = true;
    let shell = Arc::clone(&services.shell);
    let fs = Arc::clone(&services.fs);
    let (tx, rx) = flume::unbounded::<Changed>();
    let (ready_tx, ready_rx) = flume::bounded::<(Vec<Box<dyn Send>>, bool, bool)>(1);
    crate::explorer::spawn_thread("recent-watch", move || {
        let Some((folder, pins)) = shell.recent_items_paths() else {
            return;
        };
        let mut watches: Vec<Box<dyn Send>> = Vec::new();
        let files_tx = tx.clone();
        let files = fs.watch(
            &folder,
            Box::new(move |event| {
                if names_a_shortcut(&event) {
                    let _ = files_tx.send(Changed::Files);
                }
            }),
        );
        let files = match files {
            Ok(watch) => {
                watches.push(watch);
                true
            }
            Err(err) => {
                log::info!("recent files not watched: {err}");
                false
            }
        };
        let pins_watch = pins.parent().zip(pins.file_name()).map(|(dir, name)| {
            let name = name.to_owned();
            fs.watch(
                dir,
                Box::new(move |event| {
                    if names_the_file(&event, &name) {
                        let _ = tx.send(Changed::Pins);
                    }
                }),
            )
        });
        let pins = match pins_watch {
            Some(Ok(watch)) => {
                watches.push(watch);
                true
            }
            Some(Err(err)) => {
                log::info!("Quick Access pins not watched: {err}");
                false
            }
            None => false,
        };
        let _ = ready_tx.send((watches, files, pins));
    });
    cx.spawn(async move |cx| {
        let Ok((watches, files, pins)) = ready_rx.recv_async().await else {
            return;
        };
        #[expect(
            clippy::used_underscore_binding,
            reason = "the watches are only kept so they live as long as the app"
        )]
        cx.update(|cx| {
            let watch = cx.default_global::<RecentWatch>();
            watch.files_watched = files;
            watch.pins_watched = pins;
            watch._watches = watches;
        });
        while let Ok(changed) = rx.recv_async().await {
            cx.update(|cx| {
                let watch = cx.default_global::<RecentWatch>();
                match changed {
                    Changed::Files => watch.files += 1,
                    Changed::Pins => watch.pins += 1,
                }
            });
        }
    })
    .detach();
}

/// A change in the Recent folder that may be a recent file: a shortcut came, went or was used
/// again, or changes were lost. The folders in it (Quick Access's and other programs' jump
/// lists) are left out.
fn names_a_shortcut(event: &WatchEvent) -> bool {
    match event {
        WatchEvent::Changed(paths) => paths.iter().any(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
        }),
        WatchEvent::Rescan | WatchEvent::Partial => true,
    }
}

/// A change of the file `name` in its folder, or changes that were lost.
fn names_the_file(event: &WatchEvent, name: &OsString) -> bool {
    match event {
        WatchEvent::Changed(paths) => paths
            .iter()
            .any(|path| path.file_name().is_some_and(|file| same_name(file, name))),
        WatchEvent::Rescan | WatchEvent::Partial => true,
    }
}

/// Names compare as Windows does, whatever their letter case.
fn same_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

/// How many times the recent files changed, to compare with what a reader saw when it read them;
/// `None` while they aren't watched (read them at every activation then).
pub(crate) fn files_seen(cx: &App) -> Option<u64> {
    cx.try_global::<RecentWatch>()
        .filter(|watch| watch.files_watched)
        .map(|watch| watch.files)
}

/// Whether Quick Access's pins may have changed since they were last read: always while they
/// aren't watched.
pub(crate) fn pins_unread(cx: &App) -> bool {
    cx.try_global::<RecentWatch>()
        .is_none_or(|watch| !watch.pins_watched || watch.pins_read != Some(watch.pins))
}

/// Quick Access's pins are being read now (`quick_access::refresh`): a change from here on is
/// a new one.
pub(crate) fn pins_reading(cx: &mut App) {
    let watch = cx.default_global::<RecentWatch>();
    watch.pins_read = Some(watch.pins);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn only_shortcuts_and_the_pins_file_count() {
        let changed =
            |paths: &[&str]| WatchEvent::Changed(paths.iter().map(PathBuf::from).collect());
        assert!(names_a_shortcut(&changed(&[r"C:\R\report.docx.LNK"])));
        assert!(!names_a_shortcut(&changed(&[
            r"C:\R\AutomaticDestinations"
        ])));
        assert!(names_a_shortcut(&WatchEvent::Rescan));
        let pins = OsString::from("f01b4d95cf55d32a.automaticDestinations-ms");
        assert!(names_the_file(
            &changed(&[r"C:\R\A\F01B4D95CF55D32A.automaticDestinations-ms"]),
            &pins
        ));
        assert!(!names_the_file(
            &changed(&[r"C:\R\A\9b9cdc69c1c24e2b.automaticDestinations-ms"]),
            &pins
        ));
        assert!(names_the_file(&WatchEvent::Rescan, &pins));
    }
}
