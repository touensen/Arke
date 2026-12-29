// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files dropped from the temp folder are taken before the drop returns (#168).
//!
//! An archive manager (7-Zip, NanaZip and others built on 7-Zip; WinRAR) can't know where a drop
//! lands, so it extracts what was dragged to a temp folder and lists those files. 7-Zip deletes
//! that folder as soon as the drop returns; it doesn't support a drop finishing later
//! (`IDataObjectAsyncCapability`). Arke's transfers run in the background after the drop, so
//! they found the files gone.
//!
//! So dropped files under the temp folder are hard-linked into a folder of Arke's own,
//! `%TEMP%\Arke drops\<n>`, before the drop returns: the same drive, so nothing is copied and
//! it's instant whatever the size. The transfer then moves them from there, and the source can
//! delete its own copies whenever it likes. Where links aren't possible (a drive without them),
//! the file is copied instead. Files elsewhere are left as they are.
//!
//! Others go on extracting after the drop returned (#1656). A link is the same file, so what is
//! written later is in it too, but moved to another disk it ends at what was there by then. So the
//! transfer waits first ([`settle`]), on its own thread: while a program has one of the files open
//! for writing, however long that takes (a file made at its full size at once doesn't grow, so a
//! pause can't be told from the end), and then until nothing changed for a moment. What came into
//! a dropped folder meanwhile is held as well. Files nobody writes to aren't waited for.
//!
//! Folders emptied by finished transfers are removed on a later such drop, once they are old
//! enough that no transfer is about to use them.
//!
//! Virtual files (#206, `platform/src/windows/virtual_drop.rs`) are written to such a folder too, then moved.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arke_core::path::is_within;
use parking_lot::Mutex;

use crate::explorer::late_files::{self, PATIENCE, SETTLED, find_written, is_missing, measure};
use crate::explorer::ops::still_busy;
use crate::shell::{OpOutcome, OpProgress, ShellError};

/// Numbers the held-drop folders within this process.
static NEXT: AtomicU64 = AtomicU64::new(1);

/// The dropped items no transfer has read yet ([`settle`] takes them off).
static DROPPED: Mutex<Vec<Dropped>> = Mutex::new(Vec::new());

/// An item a program put in the temp folder and let be dropped.
struct Dropped {
    /// Where the transfer reads it: its held link, or where the program put it when it couldn't
    /// be held (it isn't there yet, say).
    at: PathBuf,
    /// Where the program put it.
    from: PathBuf,
}

impl Dropped {
    fn is_held(&self) -> bool {
        self.at != self.from
    }
}

/// Takes dropped files that are in the temp folder (see the module docs). Returns the paths to
/// use instead, and whether any were taken (they then should be moved, not copied, from where
/// they are now).
pub(crate) fn hold_temp_drop(paths: Vec<PathBuf>) -> (Vec<PathBuf>, bool) {
    let temp = std::env::temp_dir();
    hold_in(paths, &temp, &drops_root(&temp))
}

/// Whether any of `paths` is in the temp folder, where such a program puts what it lets be
/// dragged out, to delete it once the drop returns (see the module docs).
pub(crate) fn in_temp_folder<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> bool {
    let temp = std::env::temp_dir();
    paths.into_iter().any(|p| is_within(p, &temp))
}

/// `%TEMP%\Arke drops`.
fn drops_root(temp: &Path) -> PathBuf {
    temp.join("Arke drops")
}

/// Whether `path` is in a folder of [`new_drop_folder`]'s: what Arke wrote there itself, or holds
/// for a program that has its own.
pub(crate) fn in_drop_folder(path: &Path) -> bool {
    is_within(path, &drops_root(&std::env::temp_dir()))
}

/// A new, empty folder of Arke's own in the temp folder to hold a drop in. Clears the ones
/// finished transfers emptied.
pub(crate) fn new_drop_folder() -> std::io::Result<PathBuf> {
    let root = drops_root(&std::env::temp_dir());
    prune(&root, GRACE);
    next_folder(&root)
}

/// Makes a folder in `root` that wasn't there: one that an earlier process of the same id left
/// is not taken for it.
fn next_folder(root: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    let id = std::process::id();
    loop {
        let dir = root.join(format!("{id}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        match std::fs::create_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            made => return made.map(|()| dir),
        }
    }
}

fn hold_in(paths: Vec<PathBuf>, temp: &Path, root: &Path) -> (Vec<PathBuf>, bool) {
    let volatile = |p: &Path| is_within(p, temp) && !is_within(p, root);
    if !paths.iter().any(|p| volatile(p)) {
        return (paths, false);
    }
    prune(root, GRACE);
    let dir = match next_folder(root) {
        Ok(dir) => dir,
        Err(e) => {
            log::warn!("can't hold dropped temp files in {}: {e}", root.display());
            return (paths, false);
        }
    };
    let mut dropped = Vec::new();
    let paths: Vec<PathBuf> = paths
        .into_iter()
        .map(|path| {
            let (true, Some(name)) = (volatile(&path), path.file_name()) else {
                return path;
            };
            let held = dir.join(name);
            let taken = link_tree(&path, &held).or_else(|e| {
                let _ = remove_tree(&held);
                // A copy of a file still being written would end short: it is waited for where
                // it is instead.
                if find_written(std::slice::from_ref(&path)).is_some() {
                    return Err(e);
                }
                copy_tree(&path, &held)
            });
            let at = match taken {
                Ok(()) => held,
                Err(e) => {
                    log::warn!("can't hold dropped {}: {e}", path.display());
                    path.clone()
                }
            };
            dropped.push(Dropped {
                at: at.clone(),
                from: path,
            });
            at
        })
        .collect();
    let held_any = dropped.iter().any(Dropped::is_held);
    DROPPED.lock().extend(dropped);
    (paths, held_any)
}

/// What [`settle`] leaves for the look at the copies once the transfer is done
/// ([`Settled::checked`]).
#[derive(Default)]
pub(crate) struct Settled {
    /// The size of each dropped item as its program left it, by where the transfer reads it.
    sizes: HashMap<PathBuf, u64>,
    /// A second link to the items that were waited for, kept until their copies were looked at.
    spare: Option<Spare>,
}

/// A folder of Arke's own with a second link to each held item, removed when dropped.
struct Spare(Option<PathBuf>);

impl Drop for Spare {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            log::info!("{} stays: {e}", dir.display());
        }
    }
}

/// The most items looked at after a transfer nothing had to be waited for.
const CHECKED: usize = 64;

/// Waits until the programs the dropped items among `sources` came from are done writing them (see
/// the module docs), showing in `progress` how much has come. Returns at once for anything else.
/// `None` when cancelled meanwhile. Background thread.
pub(crate) fn settle(sources: &[PathBuf], progress: &OpProgress) -> Option<Settled> {
    let items = take_dropped(sources);
    if items.is_empty() {
        return Some(Settled::default());
    }
    let origins: Vec<PathBuf> = items.iter().map(|item| item.from.clone()).collect();
    let written = find_written(&origins);
    if written.is_none() && !items.iter().any(|item| is_missing(&item.at)) {
        // Files alone: a look into folders would take a while for nothing.
        let sizes = items
            .into_iter()
            .take(CHECKED)
            .filter_map(|item| {
                let meta = std::fs::symlink_metadata(&item.at).ok()?;
                meta.is_file().then_some((item.at, meta.len()))
            })
            .collect();
        return Some(Settled { sizes, spare: None });
    }
    let came = wait(&items, &origins, written, progress);
    // What came was shown as it came; the transfer counts its own, and its speed and time left
    // are its own too.
    progress.bytes.store(0, Ordering::Relaxed);
    progress.restart.store(true, Ordering::Relaxed);
    came.then(|| Settled {
        sizes: items
            .iter()
            .map(|item| (item.at.clone(), measure(std::slice::from_ref(&item.at)).1))
            .collect(),
        spare: keep_spare(&items),
    })
}

/// The items among `sources` that were dropped, taken off the list of those still to be read.
fn take_dropped(sources: &[PathBuf]) -> Vec<Dropped> {
    let mut dropped = DROPPED.lock();
    if dropped.is_empty() {
        return Vec::new();
    }
    let wanted: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
    let (items, rest): (Vec<Dropped>, Vec<Dropped>) = std::mem::take(&mut *dropped)
        .into_iter()
        .partition(|item| wanted.contains(item.at.as_path()));
    *dropped = rest;
    drop(dropped);
    items
}

/// Waits until nothing in `origins`, where the programs put `items`, is open for writing (`written`
/// is, as far as known) and nothing changed for [`SETTLED`]. Items that aren't there are given up
/// on after [`PATIENCE`], for the transfer to report. `false` when cancelled.
fn wait(
    items: &[Dropped],
    origins: &[PathBuf],
    mut written: Option<PathBuf>,
    progress: &OpProgress,
) -> bool {
    /// The shortest pause between two looks.
    const STEP: Duration = Duration::from_millis(SETTLED.as_millis() as u64 / 10);
    let started = Instant::now();
    let held: Vec<PathBuf> = items.iter().map(|item| item.at.clone()).collect();
    log::info!(
        "drop: waiting for {} items to be written, {written:?} now",
        items.len()
    );
    let (mut seen, mut since) = (measure(&held), started);
    let mut pause = STEP;
    while !progress.cancel.load(Ordering::Relaxed) {
        std::thread::sleep(pause);
        progress.wait_if_paused();
        let looked = Instant::now();
        // The file found last is the likeliest one to still be written: the others are looked at
        // only once it is done.
        let still = written.as_deref().is_some_and(late_files::is_written);
        if !still {
            written = find_written(origins);
        }
        if written.is_none() {
            for item in items.iter().filter(|item| item.is_held()) {
                if let Err(e) = link_new(&item.from, &item.at) {
                    log::debug!("{} isn't held whole: {e}", item.from.display());
                }
            }
        }
        let now = measure(&held);
        progress.bytes.store(now.1, Ordering::Relaxed);
        if written.is_some() || now != seen {
            (seen, since) = (now, Instant::now());
        } else {
            let quiet = since.elapsed();
            let there = !held.iter().any(|path| is_missing(path));
            if (there && quiet >= SETTLED) || quiet >= PATIENCE {
                log::info!(
                    "drop: {} items, {} bytes there after {:?} (all: {there})",
                    now.0,
                    now.1,
                    started.elapsed()
                );
                return true;
            }
        }
        // A look at a big folder takes a while: no more than half of the time goes to looking.
        pause = STEP.max(looked.elapsed());
    }
    false
}

/// Holds at `to` what came into the folder `from` since it was held. What is held already stays
/// as it is: the same files, with whatever was written to them since.
fn link_new(from: &Path, to: &Path) -> std::io::Result<()> {
    if is_missing(to) {
        return link_tree(from, to);
    }
    if std::fs::symlink_metadata(from)?.is_dir() {
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            link_new(&entry.path(), &to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// A second link to each held item of `items`, so that nothing is lost with the links the transfer
/// moves away should a copy turn out short. `None` when there is nothing to keep, or it can't be.
fn keep_spare(items: &[Dropped]) -> Option<Spare> {
    if !items.iter().any(Dropped::is_held) {
        return None;
    }
    let root = drops_root(&std::env::temp_dir());
    let dir = next_folder(&root)
        .inspect_err(|e| log::info!("can't keep dropped files in {}: {e}", root.display()))
        .ok()?;
    for item in items.iter().filter(|item| item.is_held()) {
        if let Some(name) = item.at.file_name()
            && let Err(e) = link_tree(&item.at, &dir.join(name))
        {
            log::info!("can't keep {}: {e}", item.at.display());
        }
    }
    Some(Spare(Some(dir)))
}

impl Settled {
    /// `result` of the transfer of `sources` into `dest`, where they are called `landed`: items
    /// that hold less there than their programs left are no success, and the spare link to them
    /// stays. Background thread.
    pub(crate) fn checked(
        mut self,
        result: Result<OpOutcome, ShellError>,
        sources: &[PathBuf],
        dest: &Path,
        landed: &[Arc<str>],
    ) -> Result<OpOutcome, ShellError> {
        // Some skipped: which name is whose isn't known.
        if !matches!(result, Ok(OpOutcome::Done)) || landed.len() != sources.len() {
            return result;
        }
        let mut failed = Vec::new();
        for (source, name) in sources.iter().zip(landed) {
            let Some(size) = self.sizes.get(source) else {
                continue;
            };
            let target = dest.join(&**name);
            // Not there for this process to see (a server's folder): nothing can be told. A
            // folder that merged into another holds more.
            let (items, bytes) = measure(std::slice::from_ref(&target));
            if items > 0 && bytes < *size {
                log::warn!("{} has {bytes} of {size} bytes", target.display());
                failed.push(still_busy(target));
            }
        }
        if failed.is_empty() {
            return result;
        }
        if let Some(dir) = self.spare.as_mut().and_then(|spare| spare.0.take()) {
            log::warn!("the dropped files are kept whole in {}", dir.display());
        }
        Err(ShellError::Items { failed })
    }
}

/// `from` (a file or a folder tree) hard-linked at `to`.
fn link_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(from)?.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            link_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::hard_link(from, to)
    }
}

/// `from` (a file or a folder tree) copied to `to`.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(from)?.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

fn remove_tree(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// How long an empty held-drop folder is left alone: it may be about to be filled, by another
/// operation of this Arke (an archive taken out, a drop) as by another process.
const GRACE: Duration = Duration::from_secs(600);

/// Removes held-drop folders that finished transfers left empty (with empty folders inside), once
/// nothing was put in or taken out for `grace`. Anything still holding files stays: its transfer
/// may still run, or have failed.
fn prune(root: &Path, grace: Duration) {
    fn remove_if_empty(dir: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        let mut empty = true;
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if !(is_dir && remove_if_empty(&path)) {
                empty = false;
            }
        }
        empty && std::fs::remove_dir(dir).is_ok()
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        // Asked now, not as the folder was listed with: another process may have made it anew.
        let path = entry.path();
        let old = std::fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= grace));
        if old {
            remove_if_empty(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn scratch(name: &str) -> (PathBuf, tempfile::TempDir) {
        let guard = tempfile::Builder::new()
            .prefix(&format!("arke-hold-test-{name}-"))
            .tempdir()
            .unwrap();
        (guard.path().to_path_buf(), guard)
    }

    /// Files and folders in the temp folder survive the source deleting them; files elsewhere
    /// are left alone.
    #[test]
    fn temp_files_are_held_and_others_left() {
        let (base, _guard) = scratch("held");
        let temp = base.join("temp");
        let root = temp.join("Arke drops");
        let extracted = temp.join("7zE1234");
        std::fs::create_dir_all(extracted.join("folder").join("deep")).unwrap();
        std::fs::write(extracted.join("a.txt"), b"alpha").unwrap();
        std::fs::write(extracted.join("folder").join("deep").join("b.txt"), b"beta").unwrap();
        let elsewhere = base.join("docs").join("c.txt");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere, b"gamma").unwrap();

        let dropped = vec![
            extracted.join("a.txt"),
            extracted.join("folder"),
            elsewhere.clone(),
        ];
        let (held, any) = hold_in(dropped, &temp, &root);
        assert!(any);
        assert!(
            held[0].starts_with(&root) && held[1].starts_with(&root),
            "{held:?}"
        );
        assert_eq!(held[2], elsewhere, "not in the temp folder: as it was");
        // The source cleans up its temp folder as soon as the drop returns.
        std::fs::remove_dir_all(&extracted).unwrap();
        assert_eq!(std::fs::read(&held[0]).unwrap(), b"alpha");
        assert_eq!(
            std::fs::read(held[1].join("deep").join("b.txt")).unwrap(),
            b"beta"
        );

        // A transfer moved them away. The next held drop leaves the empty folder alone: it can't
        // tell it from one that another operation just made and is about to fill.
        std::fs::remove_file(&held[0]).unwrap();
        std::fs::remove_dir_all(&held[1]).unwrap();
        let first = held[0].parent().unwrap().to_path_buf();
        std::fs::write(temp.join("d.txt"), b"delta").unwrap();
        let (again, _) = hold_in(vec![temp.join("d.txt")], &temp, &root);
        assert!(first.exists(), "it may be in use");
        // Once it is old it goes, and what holds a file doesn't.
        prune(&root, Duration::ZERO);
        assert!(!first.exists(), "emptied folder removed");
        assert!(again[0].exists());
    }

    /// A folder left by an earlier process of the same id isn't taken for a new one.
    #[test]
    fn a_new_folder_is_never_one_that_was_there() {
        let (root, _guard) = scratch("next");
        let next = NEXT.load(Ordering::Relaxed);
        let id = std::process::id();
        for n in next..next + 3 {
            std::fs::create_dir(root.join(format!("{id}-{n}"))).unwrap();
        }
        let made = next_folder(&root).unwrap();
        let first_free = root.join(format!("{id}-{}", next + 3));
        assert_eq!(made, first_free);
        assert!(made.is_dir());
    }

    /// #1656: a folder dropped while its files are still being written is held whole: what was
    /// being written, and what only came later, though the program deletes its own at once.
    #[test]
    fn files_still_coming_are_waited_for() {
        let (base, _guard) = scratch("coming");
        let temp = base.join("temp");
        let extracted = temp.join("out");
        let folder = extracted.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"alpha").unwrap();
        let mut writing = std::fs::File::create(folder.join("b.bin")).unwrap();
        writing.write_all(&[7; 1000]).unwrap();

        let (held, any) = hold_in(vec![folder.clone()], &temp, &temp.join("Arke drops"));
        assert!(any);
        let last = held[0].join("c.txt");
        let program = std::thread::spawn(move || {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(30));
                writing.write_all(&[7; 1000]).unwrap();
            }
            drop(writing);
            std::fs::write(folder.join("c.txt"), b"gamma").unwrap();
            let given_up = Instant::now() + PATIENCE;
            while is_missing(&last) && Instant::now() < given_up {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::fs::remove_dir_all(extracted).unwrap();
        });
        let progress = OpProgress::default();
        let settled = settle(&held, &progress).expect("not cancelled");
        program.join().unwrap();
        assert_eq!(std::fs::read(held[0].join("b.bin")).unwrap().len(), 11_000);
        assert_eq!(std::fs::read(held[0].join("c.txt")).unwrap(), b"gamma");
        assert_eq!(settled.sizes.get(&held[0]), Some(&11_010));
        assert_eq!(progress.bytes.load(Ordering::Relaxed), 0, "the copy's own");
        assert!(settled.spare.is_some(), "kept until the copies were seen");

        // Read once: nothing to wait for when the same path is transferred again.
        let again = settle(&held, &progress).expect("not cancelled");
        assert!(again.sizes.is_empty());
    }

    /// Cancel ends the wait for a program that never finishes.
    #[test]
    fn cancel_ends_the_wait() {
        let (base, _guard) = scratch("cancel");
        let temp = base.join("temp");
        std::fs::create_dir_all(&temp).unwrap();
        let file = temp.join("big.iso");
        let _writing = std::fs::File::create(&file).unwrap();
        let (held, _) = hold_in(vec![file], &temp, &temp.join("Arke drops"));
        let progress = Arc::new(OpProgress::default());
        let cancel = Arc::clone(&progress);
        let user = std::thread::spawn(move || {
            std::thread::sleep(SETTLED * 3);
            cancel.request_cancel();
        });
        assert!(settle(&held, &progress).is_none(), "cancelled");
        user.join().unwrap();
    }

    /// A copy shorter than what was dropped is reported, and what was dropped is kept.
    #[test]
    fn a_short_copy_is_no_success() {
        let (base, _guard) = scratch("short");
        let (from, spare, dest) = (base.join("big.iso"), base.join("spare"), base.join("dest"));
        std::fs::create_dir_all(&spare).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("big.iso"), b"short").unwrap();
        let checked = |size: u64| {
            let settled = Settled {
                sizes: HashMap::from([(from.clone(), size)]),
                spare: Some(Spare(Some(spare.clone()))),
            };
            settled.checked(
                Ok(OpOutcome::Done),
                std::slice::from_ref(&from),
                &dest,
                &[Arc::from("big.iso")],
            )
        };
        let Err(ShellError::Items { failed }) = checked(6) else {
            panic!("a byte is missing");
        };
        assert_eq!(failed[0].path, dest.join("big.iso"));
        assert!(spare.exists(), "kept");
        assert!(matches!(checked(5), Ok(OpOutcome::Done)), "whole");
        assert!(!spare.exists(), "no longer needed");
    }

    /// Nothing in the temp folder: nothing happens, not even the folder of Arke's own.
    #[test]
    fn drops_from_elsewhere_are_untouched() {
        let (base, _guard) = scratch("elsewhere");
        let temp = base.join("temp");
        let root = temp.join("Arke drops");
        let file = base.join("e.txt");
        std::fs::write(&file, b"x").unwrap();
        let (paths, any) = hold_in(vec![file.clone()], &temp, &root);
        assert_eq!(paths, [file]);
        assert!(!any);
        assert!(!root.exists());
    }
}
