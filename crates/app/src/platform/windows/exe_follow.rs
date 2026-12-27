// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Follows Arke's own exe while the resident Arke runs.
//!
//! A running exe can be renamed, or moved to another folder of its drive (a move to another drive
//! copies it and then fails to delete the running file). The folder handler registration, the COM
//! class, the shortcuts and the jump list name the exe by its path, so after such a move every
//! folder opened through the registration failed until Arke was started again from the new place.
//!
//! The exe's folder is watched, with the same directory watch a listing uses (nothing polls).
//! When a change names the exe, or changes were lost, the file system is asked where the open exe
//! is now (`own_exe::image_now`, one query). A new place is followed only when it is a move of
//! Arke's own ([`follows`]): an update sets the running exe aside as `arke.exe.old` and puts the
//! new version at its path, and the installer sets it aside as `.kept`; those are not moves. Then
//! the watch goes to the new folder, `own_exe` notes the path for everything that starts or names
//! the exe from then on, and the caller is told (the folder handler registers the new path).
//!
//! Costs nothing while nothing happens: one more directory watch, on the exe's folder, which the
//! running exe keeps from being renamed anyway. A change in that folder costs a comparison of
//! names; one that names the exe, one query of the file system.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::fs::{Fs, WatchEvent};
use parking_lot::Mutex;

/// Where the running exe is, as the file system has it.
pub(crate) trait Image: Send + Sync {
    /// Where it is now; `None` when that can't be told.
    fn now(&self) -> Option<PathBuf>;
    /// It was followed to `path`.
    fn moved_to(&self, path: &Path) {
        let _ = path;
    }
}

/// This process's exe (`arke_platform::windows::own_exe`).
pub(crate) struct OwnImage;

impl Image for OwnImage {
    fn now(&self) -> Option<PathBuf> {
        // Opened the first time, at the start of the resident Arke.
        arke_platform::windows::own_exe::hold();
        arke_platform::windows::own_exe::image_now()
    }

    fn moved_to(&self, path: &Path) {
        arke_platform::windows::own_exe::set_moved(path.to_path_buf());
    }
}

/// Follows the exe started from `exe` for the rest of the run, on a thread of its own: `moved`
/// gets each new path it was renamed or moved to.
pub(crate) fn follow(
    fs: Arc<dyn Fs>,
    image: Arc<dyn Image>,
    exe: PathBuf,
    moved: impl Fn(&Path) + Send + 'static,
) {
    crate::platform::spawn_thread("exe-follow", move || run(&*fs, &*image, exe, &moved));
}

fn run(fs: &dyn Fs, image: &dyn Image, mut at: PathBuf, moved: &dyn Fn(&Path)) {
    // What the file system called the exe at the last look. It can differ from `at`, the path the
    // exe was started by (a junction on the way, a short name), without any move.
    let Some(mut known) = image.now() else {
        log::info!("own exe: can't tell where it is, so it isn't followed");
        return;
    };
    let (look, looks) = flume::unbounded::<()>();
    // The names a change must name for a look: the exe's, as followed and as last seen.
    let names = Arc::new(Mutex::new(names_of(&at, &known)));
    let mut watch = watch_folder(fs, &at, &names, &look);
    while looks.recv().is_ok() {
        // One look for every change waiting.
        while looks.try_recv().is_ok() {}
        let Some(now) = image.now() else {
            continue;
        };
        if same_path(&now, &known) {
            continue;
        }
        known.clone_from(&now);
        *names.lock() = names_of(&at, &known);
        if !follows(&now, fs.stat(&at).is_ok()) {
            log::info!(
                "own exe: the file system has it as {} now, which isn't followed (set aside by an \
                 update, or no longer named as Arke)",
                now.display()
            );
            continue;
        }
        log::info!("own exe: moved from {} to {}", at.display(), now.display());
        let other_folder = !matches!(
            (at.parent(), now.parent()),
            (Some(from), Some(to)) if same_path(from, to)
        );
        at = now;
        *names.lock() = names_of(&at, &known);
        image.moved_to(&at);
        if other_folder {
            // The new watch first, so nothing slips between them.
            let next = watch_folder(fs, &at, &names, &look);
            drop(std::mem::replace(&mut watch, next));
        }
        moved(&at);
    }
    drop(watch);
}

/// The file names of `at` and `known`, lower case.
fn names_of(at: &Path, known: &Path) -> Vec<String> {
    [at, known]
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().to_lowercase())
        .collect()
}

/// Whether the exe the file system has at `now` is Arke's own, moved: its name is still an Arke
/// exe's (an update sets the running exe aside as `arke.exe.old`, the installer as `.kept`), and
/// nothing is at the path it was followed at before (`old_still_there`: an update put the new
/// version there).
fn follows(now: &Path, old_still_there: bool) -> bool {
    !old_still_there
        && now
            .file_name()
            .is_some_and(|name| arke_core::folder_handler::is_arke_exe(&name.to_string_lossy()))
}

/// The same path but for letter case, as Windows compares them.
fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// Watches the folder of the exe at `at`: each change naming one of `names`, and each time changes
/// were lost, asks for a look.
fn watch_folder(
    fs: &dyn Fs,
    at: &Path,
    names: &Arc<Mutex<Vec<String>>>,
    look: &flume::Sender<()>,
) -> Option<Box<dyn Send>> {
    let folder = at.parent()?;
    let names = Arc::clone(names);
    let look = look.clone();
    let on_event = Box::new(move |event: WatchEvent| {
        let ours = match &event {
            WatchEvent::Changed(paths) => paths.iter().any(|path| {
                path.file_name().is_some_and(|name| {
                    names
                        .lock()
                        .contains(&name.to_string_lossy().to_lowercase())
                })
            }),
            WatchEvent::Rescan | WatchEvent::Partial => true,
        };
        if ours {
            let _ = look.send(());
        }
    });
    fs.watch(folder, on_event)
        .inspect_err(|err| {
            log::info!(
                "own exe: can't watch {}, a move isn't followed: {err}",
                folder.display()
            );
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fake::FakeFs;
    use std::time::{Duration, Instant};

    /// An exe whose place the test sets.
    struct FakeImage(Mutex<PathBuf>);

    impl Image for FakeImage {
        fn now(&self) -> Option<PathBuf> {
            Some(self.0.lock().clone())
        }
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A rename or a move is followed; what an update or the installer sets aside is not, nor a
    /// name that isn't Arke's, nor a place where a new version took the old path.
    #[test]
    fn only_a_move_of_arkes_own_is_followed() {
        let moved = Path::new(r"D:\Tools\arke.exe");
        assert!(follows(moved, false));
        assert!(follows(
            Path::new(r"C:\Users\me\Desktop\arke-0.14.2.exe"),
            false
        ));
        assert!(!follows(moved, true), "a new version is at the old path");
        for aside in [
            r"C:\Users\me\Desktop\arke.exe.old",
            r"C:\Users\me\Desktop\arke.exe.old3",
            r"C:\Program Files\Arke\arke.exe.kept",
            r"C:\Users\me\Desktop\files.exe",
        ] {
            assert!(!follows(Path::new(aside), false), "{aside}");
        }
    }

    /// The exe renamed in its folder, then moved to another folder of its drive: each is
    /// followed, and the watch moves to the new folder. The running exe set aside by an update,
    /// with the new version at its path, is not; the next real move still is.
    #[test]
    fn a_renamed_or_moved_exe_is_followed() {
        let desktop = PathBuf::from(r"C:\Users\me\Desktop");
        let tools = PathBuf::from(r"C:\Users\me\Tools");
        let fs = FakeFs::new();
        fs.insert_dir(&desktop, Vec::new());
        fs.insert_dir(&tools, Vec::new());
        fs.add_file(&desktop, "arke.exe", 1);
        let image = Arc::new(FakeImage(Mutex::new(desktop.join("arke.exe"))));
        let (tx, moves) = flume::unbounded::<PathBuf>();
        follow(
            Arc::clone(&fs) as Arc<dyn Fs>,
            Arc::clone(&image) as Arc<dyn Image>,
            desktop.join("arke.exe"),
            move |path| {
                let _ = tx.send(path.to_path_buf());
            },
        );
        wait_until("the folder is watched", || fs.watcher_count(&desktop) == 1);
        let next = || {
            moves
                .recv_timeout(Duration::from_secs(5))
                .expect("a move is followed")
        };

        // Something else in the folder changed: no look, nothing followed.
        fs.emit_changed(&desktop, &["notes.txt"]);

        // Renamed in its folder.
        fs.remove(&desktop, "arke.exe");
        fs.add_file(&desktop, "arke-portable.exe", 1);
        *image.0.lock() = desktop.join("arke-portable.exe");
        fs.emit_changed(&desktop, &["arke.exe", "arke-portable.exe"]);
        assert_eq!(next(), desktop.join("arke-portable.exe"));
        assert_eq!(
            fs.watcher_count(&desktop),
            1,
            "the same folder stays watched"
        );

        // Moved to another folder of the drive.
        fs.remove(&desktop, "arke-portable.exe");
        fs.add_file(&tools, "arke-portable.exe", 1);
        *image.0.lock() = tools.join("arke-portable.exe");
        fs.emit_changed(&desktop, &["arke-portable.exe"]);
        assert_eq!(next(), tools.join("arke-portable.exe"));
        wait_until("the new folder is watched", || {
            fs.watcher_count(&tools) == 1 && fs.watcher_count(&desktop) == 0
        });

        // An update sets the running exe aside and puts the new version at its path. The look
        // asks whether something is at the old path; once it has, the look is done.
        fs.add_file(&tools, "arke-portable.exe.old", 1);
        *image.0.lock() = tools.join("arke-portable.exe.old");
        let statted = fs.statted().len();
        fs.emit_changed(&tools, &["arke-portable.exe", "arke-portable.exe.old"]);
        wait_until("the update's look", || fs.statted().len() > statted);

        // Then the new version is deleted and the running one renamed back as Arke: followed,
        // and it is the first move told since, so the update's was not.
        fs.remove(&tools, "arke-portable.exe");
        fs.remove(&tools, "arke-portable.exe.old");
        fs.add_file(&tools, "arke.exe", 1);
        *image.0.lock() = tools.join("arke.exe");
        fs.emit_changed(&tools, &["arke-portable.exe.old", "arke.exe"]);
        assert_eq!(next(), tools.join("arke.exe"));

        // Lost changes make it look too.
        fs.remove(&tools, "arke.exe");
        fs.add_file(&tools, "arke-2.exe", 1);
        *image.0.lock() = tools.join("arke-2.exe");
        fs.emit(&tools, &WatchEvent::Rescan);
        assert_eq!(next(), tools.join("arke-2.exe"));
    }
}
