// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File operations and the bin over the files a browser page keeps in memory. A big file takes as
//! long as on a quick disk, so the progress shows what it does on a computer.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use std::{fs, thread};

use arke_core::failure::{FailReason, from_io};
use arke_core::told;
use arke_platform::types::{Landing, PutBack};
use parking_lot::Mutex;

use crate::shell::{
    FileOp, ItemFailure, OpOutcome, OpProgress, RecycledItem, SettledOp, ShellError, Undo,
};

const BIN: &str = "/.arke/bin";
/// What a copy moves at a time, and how long that takes: about 1.6 GB/s.
const STEP: u64 = 16 << 20;
const STEP_TIME: Duration = Duration::from_millis(10);

struct Binned {
    from: PathBuf,
    deleted: SystemTime,
}

/// What is in the bin, by where it is there.
static BINNED: Mutex<Option<HashMap<PathBuf, Binned>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

type Outcome = (Result<OpOutcome, ShellError>, Option<Undo>);

struct Run<'a> {
    progress: &'a Arc<OpProgress>,
    failed: Vec<ItemFailure>,
}

struct Cancelled;

impl Run<'_> {
    fn stopped(&self) -> bool {
        self.progress.wait_if_paused();
        self.progress.cancel.load(Ordering::Relaxed)
    }

    fn fail(&mut self, path: &Path, error: &io::Error) {
        let reason = if error.kind() == io::ErrorKind::AlreadyExists {
            FailReason::NameTaken
        } else {
            from_io(error)
        };
        self.failed.push(ItemFailure::new(
            path.to_path_buf(),
            reason,
            error.to_string(),
        ));
    }

    /// Copies a file or a folder with everything in it.
    fn copy(&mut self, from: &Path, to: &Path) -> Result<bool, Cancelled> {
        let meta = match fs::metadata(from) {
            Ok(meta) => meta,
            Err(error) => {
                self.fail(from, &error);
                return Ok(false);
            }
        };
        if meta.is_dir() {
            if to.starts_with(from) {
                self.failed.push(ItemFailure::new(
                    from.to_path_buf(),
                    FailReason::Other,
                    t!("fail.into_itself").into_owned(),
                ));
                return Ok(false);
            }
            if let Err(error) = fs::create_dir(to) {
                self.fail(from, &error);
                return Ok(false);
            }
            let Ok(entries) = fs::read_dir(from) else {
                return Ok(true);
            };
            for entry in entries.flatten() {
                self.copy(&entry.path(), &to.join(entry.file_name()))?;
            }
            return Ok(true);
        }
        let mut left = meta.len();
        while left > 0 {
            if self.stopped() {
                return Err(Cancelled);
            }
            let now = left.min(STEP);
            if now == STEP {
                thread::sleep(STEP_TIME);
            }
            left -= now;
            self.progress.add_work_done(now);
        }
        match fs::copy(from, to) {
            Ok(_) => {
                self.progress.bytes.fetch_add(meta.len(), Ordering::Relaxed);
                self.progress.done.fetch_add(1, Ordering::Relaxed);
                Ok(true)
            }
            Err(error) => {
                self.fail(from, &error);
                Ok(false)
            }
        }
    }

    fn end(self, cancelled: bool) -> Result<OpOutcome, ShellError> {
        match (cancelled, self.failed.is_empty()) {
            (true, true) => Ok(OpOutcome::Cancelled),
            (true, false) => Err(ShellError::Stopped {
                partial: None,
                failed: self.failed,
            }),
            (false, true) => Ok(OpOutcome::Done),
            (false, false) => Err(ShellError::Items {
                failed: self.failed,
            }),
        }
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `name`, or with a number before its extension when it is taken in `folder`.
fn free_name(folder: &Path, name: &str, is_dir: bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if !is_dir && dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    std::iter::once(name.to_owned())
        .chain((2..).map(|n| format!("{stem} ({n}){ext}")))
        .find(|name| !exists(&folder.join(name)))
        .unwrap_or_default()
}

fn size_of(path: &Path) -> u64 {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path).map_or(0, |entries| {
            entries.flatten().map(|entry| size_of(&entry.path())).sum()
        }),
        Ok(meta) => meta.len(),
        Err(_) => 0,
    }
}

fn remove(path: &Path) -> io::Result<()> {
    if fs::metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Moves `from` to `to`, where nothing may be.
fn move_to(from: &Path, to: &Path) -> io::Result<()> {
    if from != to && exists(to) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

fn put_back(from: &Path, now: &Path) -> Option<PutBack> {
    Some(PutBack {
        now: now.to_str()?.to_owned(),
        parent: from.parent()?.to_path_buf(),
        name: from.file_name()?.to_str()?.to_owned(),
    })
}

fn recycle(path: &Path) -> io::Result<PathBuf> {
    let folder = Path::new(BIN).join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    fs::create_dir_all(&folder)?;
    let now = folder.join(
        path.file_name()
            .map_or_else(OsString::new, ToOwned::to_owned),
    );
    fs::rename(path, &now)?;
    BINNED.lock().get_or_insert_default().insert(
        now.clone(),
        Binned {
            from: path.to_path_buf(),
            deleted: SystemTime::now(),
        },
    );
    Ok(now)
}

/// Tells the folders on show what is no longer as it was, once `undo` would take it back.
fn tell(undo: &Undo) {
    let paths: Vec<PathBuf> = match undo {
        Undo::PutBack(items) => (items.iter())
            .flat_map(|item| [PathBuf::from(&item.now), item.parent.join(&item.name)])
            .collect(),
        Undo::Remove(paths) => paths.clone(),
    };
    told::changed(&paths);
}

pub(super) fn run(op: &FileOp, progress: &Arc<OpProgress>) -> Outcome {
    let outcome = carry_out(op, progress);
    if let FileOp::Delete {
        paths,
        recycle: false,
    } = op
    {
        told::changed(paths);
    }
    outcome.1.iter().for_each(tell);
    outcome
}

pub(super) fn run_settled(op: &SettledOp, progress: &Arc<OpProgress>) -> Outcome {
    if !matches!(op.op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        return run(&op.op, progress);
    }
    let outcome = carry_out_settled(op, progress);
    outcome.1.iter().for_each(tell);
    outcome
}

fn carry_out(op: &FileOp, progress: &Arc<OpProgress>) -> Outcome {
    let mut run = Run {
        progress,
        failed: Vec::new(),
    };
    let one = |result: io::Result<Undo>| match result {
        Ok(undo) => (Ok(OpOutcome::Done), Some(undo)),
        Err(error) => (Err(ShellError::Io(error)), None),
    };
    match op {
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            carry_out_settled(&SettledOp::unchecked(op.clone()), progress)
        }
        FileOp::NewFolder { parent, name } => {
            let path = parent.join(free_name(parent, name, true));
            one(fs::create_dir(&path).map(|()| Undo::Remove(vec![path])))
        }
        FileOp::NewFile { parent, name } => {
            let path = parent.join(free_name(parent, name, false));
            one(fs::write(&path, []).map(|()| Undo::Remove(vec![path])))
        }
        FileOp::Rename { path, new_name } => {
            run_renames(&mut run, &[(path.clone(), new_name.clone())], progress)
                .map_or_else(
                    || (Ok(OpOutcome::Done), None),
                    |back| (Ok(OpOutcome::Done), Some(back)),
                )
                .pipe_failures(run)
        }
        FileOp::RenameMany { items } => run_renames(&mut run, items, progress)
            .map_or_else(
                || (Ok(OpOutcome::Done), None),
                |back| (Ok(OpOutcome::Done), Some(back)),
            )
            .pipe_failures(run),
        FileOp::Delete {
            paths,
            recycle: bin,
        } => {
            progress.set_work_total(paths.len() as u64, false);
            let mut back = Vec::new();
            let mut cancelled = false;
            for path in paths {
                if run.stopped() {
                    cancelled = true;
                    break;
                }
                let gone = if *bin {
                    recycle(path).map(|now| back.extend(put_back(path, &now)))
                } else {
                    remove(path)
                };
                if let Err(error) = gone {
                    run.fail(path, &error);
                }
                progress.done.fetch_add(1, Ordering::Relaxed);
                progress.add_work_done(1);
            }
            let undo = (!back.is_empty()).then_some(Undo::PutBack(back));
            (run.end(cancelled), undo)
        }
    }
}

trait PipeFailures {
    fn pipe_failures(self, run: Run<'_>) -> Outcome;
}

impl PipeFailures for Outcome {
    /// The outcome with what `run` couldn't do.
    fn pipe_failures(self, run: Run<'_>) -> Outcome {
        (run.end(false), self.1)
    }
}

fn run_renames(
    run: &mut Run<'_>,
    items: &[(PathBuf, String)],
    progress: &Arc<OpProgress>,
) -> Option<Undo> {
    progress.set_work_total(items.len() as u64, false);
    let mut back = Vec::new();
    for (path, name) in items {
        let target = path.with_file_name(name);
        match move_to(path, &target) {
            Ok(()) => back.extend(put_back(path, &target)),
            Err(error) => run.fail(path, &error),
        }
        progress.add_work_done(1);
    }
    (!back.is_empty()).then_some(Undo::PutBack(back))
}

/// A copy or a move.
fn carry_out_settled(op: &SettledOp, progress: &Arc<OpProgress>) -> Outcome {
    let is_move = op.is_move();
    if is_move {
        progress.set_work_total(op.items.len() as u64, false);
    } else {
        let total = op.items.iter().map(|item| size_of(&item.source)).sum();
        progress.bytes_total.store(total, Ordering::Relaxed);
        progress.set_work_total(total, true);
    }
    let mut run = Run {
        progress,
        failed: Vec::new(),
    };
    let (mut made, mut back, mut cancelled) = (Vec::new(), Vec::new(), false);
    for item in &op.items {
        if run.stopped() {
            cancelled = true;
            break;
        }
        let is_dir = fs::metadata(&item.source).is_ok_and(|meta| meta.is_dir());
        let own = item
            .source
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned());
        let target = item
            .target()
            .unwrap_or_else(|| item.folder.join(free_name(&item.folder, &own, is_dir)));
        if item.landing == Landing::Replaces {
            let _ = remove(&target);
        } else if exists(&target) {
            run.fail(&item.source, &io::ErrorKind::AlreadyExists.into());
            continue;
        }
        if is_move {
            match fs::rename(&item.source, &target) {
                Ok(()) => back.extend(put_back(&item.source, &target)),
                Err(error) => run.fail(&item.source, &error),
            }
            progress.done.fetch_add(1, Ordering::Relaxed);
            progress.add_work_done(1);
            continue;
        }
        match run.copy(&item.source, &target) {
            Ok(true) => made.push(target),
            Ok(false) => {}
            Err(Cancelled) => {
                let _ = remove(&target);
                cancelled = true;
                break;
            }
        }
    }
    for folder in &op.emptied {
        let _ = fs::remove_dir(folder);
    }
    let undo = if is_move {
        (!back.is_empty()).then_some(Undo::PutBack(back))
    } else {
        (!made.is_empty()).then_some(Undo::Remove(made))
    };
    (run.end(cancelled), undo)
}

pub(super) fn undo(undo: &Undo, progress: &Arc<OpProgress>) -> Result<OpOutcome, ShellError> {
    let mut run = Run {
        progress,
        failed: Vec::new(),
    };
    progress.set_work_total(undo.len() as u64, false);
    match undo {
        Undo::PutBack(items) => {
            if let Some(gone) = items.iter().find(|item| !exists(Path::new(&item.now))) {
                return Err(ShellError::Missing {
                    name: gone.name.clone(),
                });
            }
            for item in items {
                let now = Path::new(&item.now);
                let target = item.parent.join(&item.name);
                match move_to(now, &target) {
                    Ok(()) => forget(now),
                    Err(error) => run.fail(&target, &error),
                }
                progress.add_work_done(1);
            }
        }
        Undo::Remove(paths) => {
            for path in paths {
                if let Err(error) = recycle(path) {
                    run.fail(path, &error);
                }
                progress.add_work_done(1);
            }
        }
    }
    tell(undo);
    run.end(false)
}

/// `now` has left the bin.
fn forget(now: &Path) {
    if let Some(binned) = BINNED.lock().as_mut() {
        binned.remove(now);
    }
}

pub(super) fn bin() -> Vec<RecycledItem> {
    let binned = BINNED.lock();
    let mut items: Vec<RecycledItem> = binned
        .iter()
        .flatten()
        .filter_map(|(now, item)| {
            Some(RecycledItem {
                now: now.to_str()?.to_owned(),
                name: item.from.file_name()?.to_string_lossy().into_owned(),
                from: item.from.parent()?.to_path_buf(),
                deleted: Some(item.deleted),
                size: size_of(now),
                is_dir: fs::metadata(now).is_ok_and(|meta| meta.is_dir()),
            })
        })
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.deleted));
    items
}

pub(super) fn restore(items: &[RecycledItem]) -> Result<OpOutcome, ShellError> {
    let back = items
        .iter()
        .map(|item| PutBack {
            now: item.now.clone(),
            parent: item.from.clone(),
            name: item.name.clone(),
        })
        .collect();
    undo(&Undo::PutBack(back), &Arc::default())
}

pub(super) fn purge(
    items: &[RecycledItem],
    progress: &OpProgress,
) -> Result<OpOutcome, ShellError> {
    progress.set_work_total(items.len() as u64, false);
    for item in items {
        let now = Path::new(&item.now);
        remove(now)?;
        forget(now);
        progress.add_work_done(1);
    }
    Ok(OpOutcome::Done)
}
