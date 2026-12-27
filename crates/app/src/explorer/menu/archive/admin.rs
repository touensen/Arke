// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Compressing and extracting into a folder only administrators may change.
//!
//! Such a job stops before it does anything ([`refused`]), and its card asks as a refused copy's
//! does (`explorer/elevate.rs`). After Continue it runs again as the user, in a folder of Arke's
//! own ([`Bench`]), and only what it made is moved as administrator: nothing with administrator
//! rights ever reads an archive. The system's prompt comes when that move is due. A "no" there,
//! a cancel and a failure all take the folder with what is in it away.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arke_core::archive::ArchiveError;
use gpui::Context;
use rust_i18n::t;

use super::{Compression, ExtractJob, Extraction};
use crate::archive_password::PasswordAsk;
use crate::explorer::ops::JobEnv;
use crate::explorer::{AppEvent, Explorer};
use crate::op_center::OpCenter;
use crate::shell::{FileOp, OpOutcome, OpProgress, Shell};

/// What a compression or extraction that waits for permission does once it has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pack {
    Compress(Compression),
    Extract(Extraction),
}

impl Pack {
    /// The folder it makes something in.
    pub(super) fn parent(&self) -> &Path {
        match self {
            Self::Compress(job) => &job.parent,
            Self::Extract(job) => &job.parent,
        }
    }

    /// The sentence that asks: "Compressing into “C:” needs administrator permission".
    pub(crate) fn sentence(&self) -> String {
        let place = crate::explorer::elevate::place_name(self.parent());
        match self {
            Self::Compress(_) => t!("elevate.title_compress", place = place),
            Self::Extract(_) => t!("elevate.title_extract", place = place),
        }
        .into_owned()
    }
}

/// How what a job made got to its folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Placed {
    /// It was made there, or nothing was.
    There,
    /// It was moved there as administrator, and has these names.
    AsAdmin(Vec<Arc<str>>),
    /// The system's prompt was answered no, so it isn't there.
    Refused,
    /// The move was cancelled.
    Stopped,
}

/// What a job as administrator needs besides its work.
pub(super) struct Admin {
    pub(super) env: JobEnv,
    pub(super) job: u64,
}

/// The error of a job that is to make `dest` but may not make a new file (`files`) or folder
/// (`folders`) in `parent`, known before it does anything. `None` when it may, and when it
/// couldn't be done as administrator either: then it fails where it fails. Background thread.
pub(super) fn refused(
    shell: &dyn Shell,
    parent: &Path,
    dest: &Path,
    files: bool,
    folders: bool,
) -> Option<ArchiveError> {
    if !shell.can_elevate(&[parent.to_path_buf()]) {
        return None;
    }
    let source = shell.refuses_new(parent, files, folders)?;
    Some(ArchiveError::Create {
        path: dest.to_path_buf(),
        source,
    })
}

/// What the name of a [`Bench::inside`] folder starts with; [`own_benches`]' mark, the id of the
/// process that made it and a number follow.
const BENCH_PREFIX: &str = ".arke-extract-";

/// What the names of the [`Bench::inside`] folders this user makes on this computer start with. A
/// process id alone says nothing in a folder on the network, where other computers' Arkes and
/// other users' make theirs. `None` when the user or the computer isn't known.
fn own_benches() -> Option<String> {
    let mut hash = DefaultHasher::new();
    crate::platform::sys::computer_id()?.hash(&mut hash);
    crate::platform::sys::search_service_user()?.hash(&mut hash);
    Some(format!("{BENCH_PREFIX}{:016x}-", hash.finish()))
}

/// Id of the process that made the [`Bench::inside`] folder called `name`, if it is one of those
/// that start with `mine`.
fn bench_owner(name: &str, mine: &str) -> Option<u32> {
    let (pid, n) = name.strip_prefix(mine)?.split_once('-')?;
    n.parse::<u64>().ok()?;
    pid.parse().ok()
}

/// Deletes the [`Bench::inside`] folders in `parent` that an Arke of this user on this computer
/// (`mine`, of [`own_benches`]) which ended mid-job (killed, crashed, a power cut) left there,
/// hidden, with what it had taken out. All others stay: their Arkes may still be at work. Read
/// only when names are to be asked about there: no listing pays for it.
fn remove_left_benches(parent: &Path, mine: &str, own: u32) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| bench_owner(name, mine)) else {
            continue;
        };
        let is_folder = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_folder && pid != own && !crate::platform::sys::process_running(pid) {
            match std::fs::remove_dir_all(entry.path()) {
                Ok(()) => log::info!(
                    "removed {}, left by an Arke that ended",
                    entry.path().display()
                ),
                Err(e) => log::info!("{} is not removed: {e}", entry.path().display()),
            }
        }
    }
}

/// Where a job works: in the folder it is for, or as administrator in one of Arke's own, which is
/// deleted when this is dropped.
pub(super) struct Bench {
    folder: PathBuf,
    /// The folder it is for, when that is another one.
    parent: Option<PathBuf>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        if self.parent.is_some()
            && let Err(e) = std::fs::remove_dir_all(&self.folder)
            && e.kind() != io::ErrorKind::NotFound
        {
            log::info!("{} is not removed: {e}", self.folder.display());
        }
    }
}

impl Bench {
    pub(super) fn new(parent: &Path, apart: bool) -> Result<Self, ArchiveError> {
        if !apart {
            return Ok(Self {
                folder: parent.to_path_buf(),
                parent: None,
            });
        }
        let folder = crate::explorer::new_drop_folder().map_err(|source| ArchiveError::Create {
            path: std::env::temp_dir(),
            source,
        })?;
        Ok(Self {
            folder,
            parent: Some(parent.to_path_buf()),
        })
    }

    /// A hidden folder of Arke's own in `parent` itself, for what is to be moved into `parent`
    /// with the names taken there asked about (#1818): on the same drive, so moving is renaming.
    pub(super) fn inside(parent: &Path, shell: &dyn Shell) -> Result<Self, ArchiveError> {
        let id = std::process::id();
        let mine = own_benches();
        if let Some(mine) = &mine {
            remove_left_benches(parent, mine, id);
        }
        let start = mine.as_deref().unwrap_or(BENCH_PREFIX);
        let mut n = 0_u64;
        let folder = loop {
            let folder = parent.join(format!("{start}{id}-{n}"));
            match std::fs::create_dir(&folder) {
                Ok(()) => break folder,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                Err(source) => {
                    return Err(ArchiveError::Create {
                        path: folder,
                        source,
                    });
                }
            }
        };
        let _ = shell.set_attributes(std::slice::from_ref(&folder), crate::shell::ATTR_HIDDEN, 0);
        Ok(Self {
            folder,
            parent: Some(parent.to_path_buf()),
        })
    }

    pub(super) fn folder(&self) -> &Path {
        &self.folder
    }

    /// `error` as the user is told of it: by the folder they know; and when the disk of the other
    /// one is full, by that.
    pub(super) fn told(&self, error: ArchiveError) -> ArchiveError {
        let Some(parent) = &self.parent else {
            return error;
        };
        let full = error
            .system_error()
            .is_some_and(|e| e.kind() == io::ErrorKind::StorageFull);
        if !full {
            return error.told_of(&self.folder, parent);
        }
        ArchiveError::Create {
            path: parent.clone(),
            source: crate::explorer::elevate::no_room(&self.folder),
        }
    }

    /// Moves what the job made in a folder of Arke's own (`made`) to where it is for, as
    /// administrator: names taken there are asked about first, as for any move.
    pub(super) fn place(
        &self,
        made: Vec<PathBuf>,
        admin: Option<&Admin>,
        progress: &Arc<OpProgress>,
    ) -> Result<Placed, ArchiveError> {
        let (Some(parent), Some(admin)) = (&self.parent, admin) else {
            return Ok(Placed::There);
        };
        let Some(first) = made.first().and_then(|p| p.file_name()) else {
            return Ok(Placed::AsAdmin(Vec::new()));
        };
        let first = parent.join(first);
        admin.env.tell(AppEvent::ArchiveJobPlacing(admin.job));
        // The move reports its own progress, and counts what is moved, not what is in it.
        progress.reset_work();
        let count = progress.done.swap(0, Ordering::Relaxed);
        let op = FileOp::Move {
            sources: made,
            dest: parent.clone(),
        };
        // On a thread of its own, as the copy engine wants one.
        let names = crate::explorer::ops::Names::Ask(Vec::new());
        let ran = crate::platform::sys::run_on_file_op_thread(|| {
            admin.env.run_elevated(&op, progress, &names)
        });
        progress.done.store(count, Ordering::Relaxed);
        let (result, landed) = ran.unwrap_or_else(|e| (Err(e.into()), None));
        match result {
            Ok(OpOutcome::Done) => Ok(Placed::AsAdmin(landed.unwrap_or_default())),
            Ok(OpOutcome::Cancelled) if progress.refused.load(Ordering::Relaxed) => {
                Ok(Placed::Refused)
            }
            Ok(OpOutcome::Cancelled) => Ok(Placed::Stopped),
            Err(e) => Err(ArchiveError::Create {
                path: first,
                source: io::Error::other(e.to_string()),
            }),
        }
    }
}

/// What is directly in `folder`.
pub(super) fn contents(folder: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    read.flatten().map(|entry| entry.path()).collect()
}

impl Explorer {
    /// Asks on the card of `job`, which `error` ended, to run it as administrator. `name` is what
    /// the card calls it. `false` when that wouldn't help.
    pub(super) fn ask_admin_for(
        &self,
        job: &ExtractJob,
        name: &str,
        error: &ArchiveError,
        cx: &mut Context<Self>,
    ) -> bool {
        let denied = matches!(error, ArchiveError::Create { source, .. }
            if source.kind() == io::ErrorKind::PermissionDenied);
        let (id, pack) = (job.job, &job.pack);
        let parent = pack.parent().to_path_buf();
        let paths = std::slice::from_ref(&parent);
        if !denied || job.as_admin || !self.services.shell.can_elevate(paths) {
            return false;
        }
        let op = FileOp::Move {
            sources: vec![parent.join(name)],
            dest: parent,
        };
        let pane = cx.entity_id();
        OpCenter::ask_admin(cx, id, op, Some(pack.clone()), None, 0, pane);
        true
    }

    /// Continue, on the card of a compression or extraction: `job` runs again, as administrator.
    pub(in crate::explorer) fn pack_as_admin(
        &mut self,
        job: u64,
        progress: Arc<OpProgress>,
        pack: Pack,
        cx: &mut Context<Self>,
    ) {
        match pack {
            Pack::Compress(work) => self.run_compression(work, Some((job, progress)), cx),
            Pack::Extract(work) => self.run_extraction(work, None, Some((job, progress)), cx),
        }
    }

    /// The password an extraction stopped for was given. One as administrator goes on as such,
    /// without its card asking again.
    pub(crate) fn extract_with(
        &mut self,
        ask: PasswordAsk,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let work = Extraction {
            archive: ask.archive,
            here: ask.here,
            parent: ask.parent,
        };
        if !ask.as_admin {
            self.run_extraction(work, password, None, cx);
            return;
        }
        let name = super::file_name_of(&work.archive);
        let (job, progress) = OpCenter::begin(cx, "op.extract", Some((name.clone(), 1)));
        let op = FileOp::Move {
            sources: vec![work.parent.join(&name)],
            dest: work.parent.clone(),
        };
        let pane = cx.entity_id();
        OpCenter::prepare_admin(cx, job, op, Pack::Extract(work.clone()), pane);
        self.run_extraction(work, password, Some((job, progress)), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{BENCH_PREFIX, bench_owner, own_benches, remove_left_benches};

    const MINE: &str = ".arke-extract-00000000000000aa-";

    #[test]
    fn a_bench_is_known_by_its_name() {
        let owner = |rest: &str| bench_owner(&format!("{MINE}{rest}"), MINE);
        assert_eq!(owner("8032-0"), Some(8032));
        assert_eq!(owner("8032-17"), Some(8032));
        assert_eq!(owner("notes"), None);
        assert_eq!(owner("8032"), None);
        assert_eq!(owner("x-0"), None);
        assert_eq!(bench_owner(".arke-extract-8032-0", MINE), None);
        assert_eq!(own_benches(), own_benches());
        if let Some(mine) = own_benches() {
            assert!(mine.starts_with(BENCH_PREFIX) && mine != MINE, "{mine}");
        }
    }

    /// In a folder on the network, the process of another computer's or another user's folder
    /// can't be looked up here: only this user's own from here goes, once its Arke has ended.
    #[test]
    fn only_this_users_left_benches_from_here_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        // No process has that id.
        let ended = u32::MAX - 3;
        let left = format!("{MINE}{ended}-0");
        let others = [
            format!("{MINE}{}-0", std::process::id()),
            format!(".arke-extract-00000000000000bb-{ended}-0"),
            format!(".arke-extract-{ended}-0"),
        ];
        for name in others.iter().chain([&left]) {
            std::fs::create_dir(dir.path().join(name)).unwrap();
            std::fs::write(dir.path().join(name).join("a.txt"), "half").unwrap();
        }
        remove_left_benches(dir.path(), MINE, 0);
        assert!(!dir.path().join(&left).exists());
        for name in &others {
            assert!(dir.path().join(name).join("a.txt").exists(), "{name}");
        }
    }
}
