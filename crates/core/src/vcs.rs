// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What Git and Subversion would say of a folder's items: as committed, changed, added, in
//! conflict or not under version control, for the marks after the names (#271).
//!
//! Read from the working copy's own records (Git's index and objects, Subversion's `wc.db`), and
//! never by running `git` or `svn`: both run programs a working copy's configuration names, so
//! opening a folder somebody else made would run what they like.
//!
//! - A file whose size and date are what the records have is unchanged, as both programs take it;
//!   only one whose date alone differs is read and compared ([`Compared`] keeps the answers).
//! - A folder tells the worst of what is below it: that takes listing the folders with files under
//!   version control in it, and ends at the first change found.
//! - "Unchanged" is a claim, so it is only made of what was looked at: what can't be read, isn't
//!   on the disk (a file kept in the cloud) or was told to be left alone has no mark, and neither
//!   has a folder with such an item and nothing worse.
//! - Files not under version control only count for themselves, not for the folders above them, and
//!   ignored ones have no mark.
//! - A folder that is a working copy itself (a project seen from the folder it is in, a submodule)
//!   tells what is in it as a whole, by its own records.
//! - The records name other places (`.git` can be a file that does), and somebody else may have
//!   written them: one that leads to a server isn't gone to, unless the working copy is on it
//!   itself.
//!
//! Everything here reads the disk: background threads only.

mod git;
mod objects;
mod sqlite;
mod svn;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;

/// How an item compares with what version control has of it, the least important first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VcsStatus {
    /// As it is in the last commit, or a folder whose files under version control all are.
    Unchanged,
    /// Not under version control, and not ignored.
    Untracked,
    /// New: in the next commit, and not in the last one.
    Added,
    /// Changed since the last commit, or a folder with a change in it.
    Modified,
    /// A merge left it for the user to settle, or a folder with such a file.
    Conflicted,
}

/// What version control says of a folder's items.
#[derive(Debug, Default)]
pub struct VcsScan {
    /// The folder where version control keeps its records: they change when something is added or
    /// committed, which nothing in the folder shown tells. `None` when it is in no working copy,
    /// or in one whose records make no sense.
    pub records: Option<PathBuf>,
    /// The items with something to tell, by name.
    pub items: HashMap<Arc<str>, VcsStatus>,
    /// In no working copy: the folders in it that are one.
    pub own: Vec<Arc<str>>,
    /// The items [`Seen::Same`] was said of.
    pub same: Vec<Arc<str>>,
    /// The items whose own records can't be read now: what they had is the best that is known.
    pub unread: Vec<Arc<str>>,
}

/// What is known already of a folder that may be a working copy itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Nothing.
    New,
    /// It is none.
    Plain,
    /// It is one, and what was told of it is good enough.
    Same,
}

/// What is told while a folder is still being read: a large project may take a while, and the
/// others needn't wait for it.
#[derive(Debug)]
pub enum Told<'a> {
    /// The folder is in no working copy, but these in it are one.
    Own(&'a [Arc<str>]),
    /// The status of an item.
    Is(&'a Arc<str>, VcsStatus),
}

/// Files read and compared before, so a file whose date changed and nothing else (a large one, or
/// one of many) isn't read again each time its folder is looked at.
#[derive(Debug, Default)]
pub struct Compared(HashMap<PathBuf, Answer>);

#[derive(Debug)]
struct Answer {
    size: u64,
    modified: Option<SystemTime>,
    recorded: Recorded,
    same: bool,
}

/// The records of a working copy couldn't be read now (another program holds them, their drive is
/// busy), or nobody waits any more: what they told before still is the best that is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unread;

/// The records of a working copy found above a folder.
enum Records {
    /// The folder `.git` is, or names.
    Git(PathBuf),
    /// The `.svn` folder.
    Svn(PathBuf),
}

/// Whether `name` is the folder (or file) version control keeps its records in.
fn is_records(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".svn")
}

/// The records of the folder `root`, if it is the top of a working copy.
enum Top {
    None,
    /// They are somewhere they aren't followed to ([`led`]).
    Elsewhere,
    Records(Records),
}

fn top(fs: &dyn Fs, root: &Path) -> Result<Top, Unread> {
    let git = root.join(".git");
    if let Ok(entry) = fs.stat(&git) {
        let records = git::records(fs, root, git, &entry)?;
        return Ok(records.map_or(Top::Elsewhere, |records| {
            Top::Records(Records::Git(records))
        }));
    }
    let svn = root.join(".svn");
    Ok(if fs.stat(&svn.join(svn::DATABASE)).is_ok() {
        Top::Records(Records::Svn(svn))
    } else {
        Top::None
    })
}

/// Whether `entry` can be looked into for records of its own: not a link, which leads elsewhere,
/// nor a folder kept in the cloud, which would be fetched from there.
fn may_be_top(entry: &Entry) -> bool {
    entry.kind == EntryKind::Dir && !entry.is_cloud_placeholder()
}

/// The working copy `dir` is in: its top folder, and its records. None inside the records.
fn working_copy(fs: &dyn Fs, dir: &Path) -> Result<Option<(PathBuf, Records)>, Unread> {
    if dir
        .components()
        .any(|part| part.as_os_str().to_str().is_some_and(is_records))
    {
        return Ok(None);
    }
    for root in dir.ancestors() {
        match top(fs, root)? {
            Top::None => {}
            Top::Elsewhere => return Ok(None),
            Top::Records(records) => return Ok(Some((root.to_path_buf(), records))),
        }
    }
    Ok(None)
}

/// What the working copy at `root` is as a whole. `at`: the commit another repository has it at,
/// for a submodule. `None` when that can't be told, or nothing in it is under version control.
fn whole(
    fs: &dyn Fs,
    compared: &mut Compared,
    stale: &dyn Fn() -> bool,
    root: &Path,
    records: Records,
    at: Option<git::Oid>,
) -> Result<Option<VcsStatus>, Unread> {
    let mut look = Look {
        fs,
        root: root.to_path_buf(),
        folds: fs.folds_case(root),
        compared,
        stale,
        sure: true,
    };
    let status = match records {
        Records::Git(records) => match git::Repository::open(fs, root, records)? {
            Some(mut git) => git.whole(&mut look, at)?,
            None => None,
        },
        Records::Svn(_) if at.is_some() => None,
        Records::Svn(records) => svn::whole(&mut look, &records)?,
    };
    // Cut short, it says nothing.
    if stale() { Err(Unread) } else { Ok(status) }
}

/// Where `named`, a path read from the records of the working copy at `root`, leads from the
/// folder `from`. `None` when that is a server, unless `root` is on the same share: asking a
/// server for anything tells it who asks, and whoever made the records would only have to have the
/// folder opened for that. So is a path spelled for a device, which may be one too.
///
/// Judged by the name alone; nothing is asked of the disk.
fn led(root: &Path, from: &Path, named: &str) -> Option<PathBuf> {
    let to = crate::path::normalize(&from.join(named));
    let volume = crate::watches::volume_key;
    if volume(&to) == volume(root) {
        return Some(to);
    }
    let drive = matches!(
        to.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    (drive && !crate::fs::is_network_path(&to)).then_some(to)
}

/// The file `path` of the records, if there is one.
fn read_if_there(fs: &dyn Fs, path: &Path) -> Result<Option<Vec<u8>>, Unread> {
    match fs.read(path, u64::MAX) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Unread),
    }
}

/// Reads the marks of folders, one after the other: those in the same repository share one reading
/// of its records, which is most of the work in a large one.
pub struct Scanner<'a> {
    fs: &'a dyn Fs,
    compared: &'a mut Compared,
    /// Says once nobody waits any more.
    stale: &'a dyn Fn() -> bool,
    /// The repository of the folder last read.
    git: Option<git::Repository<'a>>,
}

impl<'a> Scanner<'a> {
    /// `stale` ends what is being read once it says that nobody waits any more.
    pub fn new(fs: &'a dyn Fs, compared: &'a mut Compared, stale: &'a dyn Fn() -> bool) -> Self {
        Self {
            fs,
            compared,
            stale,
            git: None,
        }
    }

    /// What version control says of `entries`, the items of the folder `dir`: `told` as each is
    /// known, and all in the end. In no working copy, `seen` says what is known already of a
    /// folder in it.
    pub fn scan(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        seen: &dyn Fn(&Entry) -> Seen,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<VcsScan, Unread> {
        match self.inside(dir, entries, told)? {
            Some(scan) => Ok(scan),
            None => self.outside(dir, entries, seen, told),
        }
    }

    /// The folder `dir` in no working copy: those of its folders that are one.
    fn outside(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        seen: &dyn Fn(&Entry) -> Seen,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<VcsScan, Unread> {
        let mut scan = VcsScan::default();
        let mut found = Vec::new();
        for entry in entries.iter().filter(|entry| may_be_top(entry)) {
            if (self.stale)() {
                return Err(Unread);
            }
            let name = Arc::clone(&entry.name);
            match seen(entry) {
                Seen::Plain => continue,
                Seen::Same => scan.same.push(Arc::clone(&name)),
                Seen::New => {
                    let root = dir.join(&*name);
                    match top(self.fs, &root) {
                        Ok(Top::None | Top::Elsewhere) => continue,
                        Ok(Top::Records(records)) => {
                            found.push((Arc::clone(&name), root, records));
                        }
                        Err(Unread) => scan.unread.push(Arc::clone(&name)),
                    }
                }
            }
            scan.own.push(name);
        }
        if !scan.own.is_empty() {
            told(Told::Own(&scan.own));
        }
        for (name, root, records) in found {
            match whole(self.fs, self.compared, self.stale, &root, records, None) {
                Ok(Some(status)) => {
                    told(Told::Is(&name, status));
                    scan.items.insert(name, status);
                }
                Ok(None) => {}
                Err(Unread) if (self.stale)() => return Err(Unread),
                Err(Unread) => scan.unread.push(name),
            }
        }
        Ok(scan)
    }

    /// The folder `dir` in a working copy; `None` when it is in none.
    fn inside(
        &mut self,
        dir: &Path,
        entries: &[Entry],
        told: &mut dyn FnMut(Told<'_>),
    ) -> Result<Option<VcsScan>, Unread> {
        let Some((root, records)) = working_copy(self.fs, dir)? else {
            return Ok(None);
        };
        let mut look = Look {
            fs: self.fs,
            folds: self.fs.folds_case(&root),
            root,
            compared: &mut *self.compared,
            stale: self.stale,
            sure: true,
        };
        let Some(below) = look.key_of(dir) else {
            return Ok(None);
        };
        match records {
            Records::Git(records) => {
                self.git = match self.git.take() {
                    Some(git) if git.is(&look.root, &records) => Some(git),
                    _ => git::Repository::open(self.fs, &look.root, records)?,
                };
                let Some(git) = &mut self.git else {
                    return Ok(None);
                };
                git.scan(&mut look, dir, &below, entries, told)
            }
            // Whatever goes wrong there, the database couldn't be asked.
            Records::Svn(records) => svn::scan(&mut look, dir, &below, &records, entries, told)
                .map(Some)
                .ok_or(Unread),
        }
    }
}

/// The hash of a file's content the records have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recorded {
    /// Git's, of the content with a header before it.
    Blob(git::Oid),
    /// Subversion's SHA-1 of the content alone.
    Plain([u8; 20]),
}

/// A date the records have, in units of `unit` nanoseconds: they don't all keep it as exactly as
/// the file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    nanos: i128,
    unit: i128,
}

impl Stamp {
    fn is(self, modified: SystemTime) -> bool {
        nanos_of(modified).div_euclid(self.unit) == self.nanos.div_euclid(self.unit)
    }
}

/// `time` in nanoseconds since 1970, negative before.
fn nanos_of(time: SystemTime) -> i128 {
    let whole = |time: Duration| i128::try_from(time.as_nanos()).unwrap_or(i128::MAX);
    time.duration_since(UNIX_EPOCH)
        .map_or_else(|before| -whole(before.duration()), whole)
}

/// A file under version control, as the records have it.
#[derive(Debug)]
struct Tracked {
    /// Its size when it was last known to be unchanged; `None` when the records don't say.
    size: Option<u64>,
    /// Its date then; `None` when that proves nothing.
    stamp: Option<Stamp>,
    /// `None`: nothing to compare its content with.
    recorded: Option<Recorded>,
    /// Whether it may be run, where the file system knows and the records are to be believed.
    runs: Option<bool>,
    /// What the records alone tell.
    status: Option<VcsStatus>,
    /// A link, which a system without them has as a file that names where it leads.
    link: bool,
    /// It may be missing or differ: the user told version control not to look at it, or it is of a
    /// kind that isn't compared. Nothing is claimed of it.
    let_be: bool,
    /// It is to be missing: only a part of the working copy is on the disk.
    left_out: bool,
}

/// Another repository in this one, which has it at one of its commits.
#[derive(Debug)]
struct Submodule {
    recorded: git::Oid,
    /// See [`Tracked`].
    status: Option<VcsStatus>,
    let_be: bool,
    left_out: bool,
}

/// What the records have of one folder; names are keys ([`Look::fold`]).
#[derive(Debug, Default)]
struct Folder {
    files: HashMap<String, Tracked>,
    /// Its folders with something under version control, and what the records alone tell of each.
    folders: HashMap<String, Option<VcsStatus>>,
    submodules: HashMap<String, Submodule>,
    /// It is under version control itself, whatever is in it: only Subversion has such folders.
    versioned: bool,
    /// The records don't have all of it: an update was cut short.
    partial: bool,
}

/// What a file is by its size and date.
enum Glance {
    Is(Option<VcsStatus>),
    /// Its content tells, next to this.
    Read(Recorded),
}

/// What a walk through a folder leaves to look at, and what it can claim.
struct Walk<'t> {
    /// Something in it is unchanged.
    any: bool,
    /// Nothing in it is unknown.
    sure: bool,
    /// The folders still to go through.
    folders: Vec<(String, PathBuf)>,
    /// The files only their content tells of, and the other repositories: they take the longest,
    /// and one change found before spares them all.
    files: Vec<(PathBuf, Entry, Recorded)>,
    submodules: Vec<(PathBuf, &'t Submodule)>,
}

/// What it means that a folder of the records isn't on the disk.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Missing {
    /// Nothing: all of it was left out of the working copy.
    LeftOut,
    Unknown,
    Change,
}

/// What a submodule is.
enum Inner {
    /// Not there: it wasn't fetched, which is no change.
    Absent,
    Is(Option<VcsStatus>),
}

/// The folders with something under version control in the part of the working copy looked at, by
/// their path below its top, `/` between the names and "" for the top.
type Tree = HashMap<String, Folder>;

/// `name` in the folder `parent`, as [`Tree`] names it.
fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// Whether `path` is in the folder `below` of [`Tree`], or in one below it.
fn is_below(path: &str, below: &str) -> bool {
    below.is_empty()
        || path
            .strip_prefix(below)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The folder of [`Tree`] `path` is in, and its own name.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The entry of `folder` in `tree`, made with the folders above it down from `base`.
fn folder_in<'t>(tree: &'t mut Tree, base: &str, folder: &str) -> &'t mut Folder {
    if !tree.contains_key(folder) {
        tree.insert(folder.to_owned(), Folder::default());
        let mut at = folder;
        while at != base {
            let (parent, name) = split(at);
            // One that was there is in the folder above it already.
            let known = tree.contains_key(parent);
            tree.entry(parent.to_owned())
                .or_default()
                .folders
                .entry(name.to_owned())
                .or_default();
            if known {
                break;
            }
            at = parent;
        }
    }
    tree.entry(folder.to_owned()).or_default()
}

/// One look at a working copy.
struct Look<'a> {
    fs: &'a dyn Fs,
    /// Its top folder.
    root: PathBuf,
    /// Names there match whatever their letter case.
    folds: bool,
    compared: &'a mut Compared,
    stale: &'a dyn Fn() -> bool,
    /// What is added but not committed is known: without that, nothing is claimed to be unchanged.
    sure: bool,
}

impl Look<'_> {
    /// `name` as names are compared here.
    fn fold(&self, name: &str) -> String {
        if self.folds {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    /// `dir` below the top, as [`Tree`] names it.
    fn key_of(&self, dir: &Path) -> Option<String> {
        let below = dir.strip_prefix(&self.root).ok()?;
        let parts: Option<Vec<String>> = below
            .components()
            .map(|part| part.as_os_str().to_str().map(|name| self.fold(name)))
            .collect();
        Some(parts?.join("/"))
    }

    /// What an item found the same as in the records is.
    fn unchanged(&self) -> Option<VcsStatus> {
        self.sure.then_some(VcsStatus::Unchanged)
    }

    /// What `entry`, the file at `path`, is: what the records tell, or whether it was changed.
    fn file(&mut self, path: &Path, entry: &Entry, tracked: &Tracked) -> Option<VcsStatus> {
        match self.glance(entry, tracked) {
            Glance::Is(status) => status,
            Glance::Read(recorded) => self.content(path, entry, recorded),
        }
    }

    fn glance(&self, entry: &Entry, tracked: &Tracked) -> Glance {
        const CHANGED: Glance = Glance::Is(Some(VcsStatus::Modified));
        if tracked.status.is_some() || tracked.let_be {
            return Glance::Is(tracked.status);
        }
        let dated = matches!(
            (tracked.stamp, entry.modified),
            (Some(stamp), Some(modified)) if stamp.is(modified)
        );
        match entry.kind {
            // Where the records have a file, its content is another file's.
            EntryKind::Link { .. } => {
                let same = tracked.link && dated;
                return Glance::Is(self.unchanged().filter(|_| same));
            }
            EntryKind::Dir => return CHANGED,
            EntryKind::File => {}
        }
        if let Some(runs) = tracked.runs
            && entry.mode != 0
            && (entry.mode & 0o100 != 0) != runs
        {
            return CHANGED;
        }
        // Git keeps the lower half of a size only.
        let size = match tracked.recorded {
            Some(Recorded::Blob(_)) => entry.size & u64::from(u32::MAX),
            Some(Recorded::Plain(_)) | None => entry.size,
        };
        if tracked.size.is_some_and(|recorded| recorded != size) {
            return CHANGED;
        }
        if dated {
            return Glance::Is(self.unchanged());
        }
        // Reading it would download it, for a date the sync client may have set.
        if entry.is_cloud_placeholder() {
            return Glance::Is(None);
        }
        tracked.recorded.map_or(CHANGED, Glance::Read)
    }

    /// What `entry`, the file at `path`, is by its content.
    fn content(&mut self, path: &Path, entry: &Entry, recorded: Recorded) -> Option<VcsStatus> {
        let known = self.compared.0.get(path).filter(|known| {
            known.size == entry.size
                && known.modified == entry.modified
                && known.recorded == recorded
        });
        let same = if let Some(known) = known {
            known.same
        } else {
            // Can't be read, or nobody waits: nothing is known of it, and nothing claimed.
            let same = self.same_content(path, entry.size, recorded)?;
            self.compared.0.insert(
                path.to_path_buf(),
                Answer {
                    size: entry.size,
                    modified: entry.modified,
                    recorded,
                    same,
                },
            );
            same
        };
        if same {
            self.unchanged()
        } else {
            Some(VcsStatus::Modified)
        }
    }

    /// Whether the file at `path`, `size` long, holds what `recorded` is the hash of: as it is,
    /// with the line ends version control keeps (`\n`, where Windows has `\r\n`), or through Git
    /// LFS.
    fn same_content(&self, path: &Path, size: u64, recorded: Recorded) -> Option<bool> {
        let (as_is, line_ends) = self.hash(path, size, recorded, false)?;
        if as_is == recorded {
            return Some(true);
        }
        if line_ends > 0 {
            let (plain, _) = self.hash(path, size.checked_sub(line_ends)?, recorded, true)?;
            if plain == recorded {
                return Some(true);
            }
        }
        if let Recorded::Blob(oid) = recorded {
            let mut whole = Sha256::new();
            self.each_piece(path, |piece| whole.update(piece))?;
            let pointer = git::lfs_pointer(&whole.finalize(), size);
            return Some(git::Oid::of_blob(oid, pointer.as_bytes()) == oid);
        }
        Some(false)
    }

    /// Reads the file at `path` in pieces. `None` when it can't be read or nobody waits any more.
    fn each_piece(&self, path: &Path, mut each: impl FnMut(&[u8])) -> Option<()> {
        let mut file = self.fs.open_sequential(path).ok()?;
        let mut piece = vec![0; 256 * 1024];
        loop {
            if (self.stale)() {
                return None;
            }
            match file.read(&mut piece) {
                Ok(0) => return Some(()),
                Ok(n) => each(&piece[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// The hash of the file at `path` as `like` is one, taken as `size` long, and how many line
    /// ends in it are `\r\n`; with `plain` those are hashed as `\n`.
    fn hash(&self, path: &Path, size: u64, like: Recorded, plain: bool) -> Option<(Recorded, u64)> {
        let mut hasher = Hasher::new(like, size);
        let mut line_ends = 0;
        // A `\r` at the end of a piece waits for what follows it.
        let mut held = false;
        self.each_piece(path, |piece| {
            let mut from = 0;
            if held {
                held = false;
                if piece[0] == b'\n' {
                    line_ends += 1;
                } else if plain {
                    hasher.update(b"\r");
                }
            }
            for at in memchr::memchr_iter(b'\r', piece) {
                match piece.get(at + 1) {
                    Some(b'\n') => {
                        line_ends += 1;
                        if plain {
                            hasher.update(&piece[from..at]);
                            from = at + 1;
                        }
                    }
                    Some(_) => {}
                    None => {
                        held = true;
                        if plain {
                            hasher.update(&piece[from..at]);
                            from = at + 1;
                        }
                    }
                }
            }
            hasher.update(&piece[from..]);
        })?;
        if held && plain {
            hasher.update(b"\r");
        }
        Some((hasher.finish(), line_ends))
    }

    /// What the folder at `path`, `key` in `tree`, holds that is worth a mark; `known` is what the
    /// records alone tell of it.
    fn folder(
        &mut self,
        tree: &Tree,
        key: &str,
        path: &Path,
        known: Option<VcsStatus>,
    ) -> Option<VcsStatus> {
        let recorded = worst_recorded(tree, key).max(known);
        match recorded {
            Some(VcsStatus::Conflicted) => return recorded,
            // All of it is new, whatever happened to it since.
            _ if known == Some(VcsStatus::Added) => return known,
            Some(_) => return Some(VcsStatus::Modified),
            None => {}
        }
        let mut walk = Walk {
            any: false,
            sure: self.sure,
            folders: vec![(key.to_owned(), path.to_path_buf())],
            files: Vec::new(),
            submodules: Vec::new(),
        };
        while let Some((key, path)) = walk.folders.pop() {
            if (self.stale)() {
                return None;
            }
            if self.finds_change(tree, &key, &path, &mut walk) {
                return Some(VcsStatus::Modified);
            }
        }
        for (path, entry, recorded) in std::mem::take(&mut walk.files) {
            if (self.stale)() {
                return None;
            }
            match self.content(&path, &entry, recorded) {
                Some(VcsStatus::Unchanged) => walk.any = true,
                Some(_) => return Some(VcsStatus::Modified),
                None => walk.sure = false,
            }
        }
        for (path, submodule) in std::mem::take(&mut walk.submodules) {
            if (self.stale)() {
                return None;
            }
            match self.submodule(&path, submodule) {
                Ok(Inner::Absent) => {}
                Ok(Inner::Is(Some(VcsStatus::Unchanged))) => walk.any = true,
                Ok(Inner::Is(Some(_))) => return Some(VcsStatus::Modified),
                Ok(Inner::Is(None)) | Err(Unread) => walk.sure = false,
            }
        }
        (walk.any && walk.sure).then_some(VcsStatus::Unchanged)
    }

    /// Whether a look at the folder at `path`, `key` in `tree`, finds a change; `walk` gets what
    /// is still to be looked at.
    fn finds_change<'t>(
        &self,
        tree: &'t Tree,
        key: &str,
        path: &Path,
        walk: &mut Walk<'t>,
    ) -> bool {
        let (Some(folder), Ok(listing)) = (tree.get(key), self.fs.read_dir(path)) else {
            walk.sure = false;
            return false;
        };
        walk.any |= folder.versioned;
        walk.sure &= !folder.partial;
        let mut whole = true;
        let mut here: HashMap<String, Entry> = listing
            .inspect(|entry| whole &= entry.is_ok())
            .flatten()
            .map(|entry| (self.fold(&entry.name), entry))
            .collect();
        // What isn't in a listing cut short may still be there.
        let gone = |missing: Missing| if whole { missing } else { Missing::Unknown };
        for (name, tracked) in &folder.files {
            let found = match here.remove(name) {
                Some(entry) => match self.glance(&entry, tracked) {
                    Glance::Is(Some(VcsStatus::Unchanged)) => {
                        walk.any = true;
                        continue;
                    }
                    Glance::Is(Some(_)) => Missing::Change,
                    Glance::Is(None) => Missing::Unknown,
                    Glance::Read(recorded) => {
                        walk.files.push((path.join(&*entry.name), entry, recorded));
                        continue;
                    }
                },
                None => gone(missing(tracked.let_be, tracked.left_out)),
            };
            if found == Missing::Change {
                return true;
            }
            walk.sure &= found == Missing::LeftOut;
        }
        for name in folder.folders.keys() {
            let key = join(key, name);
            let found = match here.remove(name) {
                Some(entry) if entry.kind == EntryKind::Dir => {
                    walk.folders.push((key, path.join(&*entry.name)));
                    continue;
                }
                Some(_) => Missing::Unknown,
                None => gone(missing_folder(tree, &key)),
            };
            if found == Missing::Change {
                return true;
            }
            walk.sure &= found == Missing::LeftOut;
        }
        for (name, submodule) in &folder.submodules {
            let found = match here.remove(name) {
                Some(entry) if may_be_top(&entry) => {
                    walk.submodules.push((path.join(&*entry.name), submodule));
                    continue;
                }
                Some(_) => Missing::Unknown,
                None => gone(missing(submodule.let_be, submodule.left_out)),
            };
            if found == Missing::Change {
                return true;
            }
            walk.sure &= found == Missing::LeftOut;
        }
        false
    }

    /// What the submodule at `path` is: at another commit than recorded, or with changes in it.
    fn submodule(&mut self, path: &Path, submodule: &Submodule) -> Result<Inner, Unread> {
        if submodule.status.is_some() || submodule.let_be {
            return Ok(Inner::Is(submodule.status));
        }
        let records = match top(self.fs, path)? {
            Top::None => return Ok(Inner::Absent),
            Top::Elsewhere => return Ok(Inner::Is(None)),
            Top::Records(records) => records,
        };
        let at = Some(submodule.recorded);
        let status = whole(self.fs, self.compared, self.stale, path, records, at)?;
        Ok(Inner::Is(status.filter(|status| {
            self.sure || *status != VcsStatus::Unchanged
        })))
    }

    /// What `entry`, the folder at `path` the records don't know, is when it is a working copy
    /// itself; `None` when it isn't.
    fn another(&mut self, path: &Path, entry: &Entry) -> Result<Option<Inner>, Unread> {
        if !may_be_top(entry) {
            return Ok(None);
        }
        let records = match top(self.fs, path)? {
            Top::None => return Ok(None),
            Top::Elsewhere => return Ok(Some(Inner::Is(None))),
            Top::Records(records) => records,
        };
        let status = whole(self.fs, self.compared, self.stale, path, records, None)?;
        Ok(Some(Inner::Is(status)))
    }

    /// The marks of `entries`, the items of the folder `dir` (`below` in `tree`), in `scan`, each
    /// `told` as it is known. `untracked` says whether one the records don't know is worth
    /// telling, and not ignored. `None` when nobody waits any more.
    fn marks(
        &mut self,
        tree: &Tree,
        (dir, below): (&Path, &str),
        entries: &[Entry],
        scan: &mut VcsScan,
        untracked: &mut dyn FnMut(&Path, &Entry) -> bool,
        told: &mut dyn FnMut(Told<'_>),
    ) -> Option<()> {
        let nothing = Folder::default();
        let folder = tree.get(below).unwrap_or(&nothing);
        for entry in entries.iter().filter(|entry| !is_records(&entry.name)) {
            if (self.stale)() {
                return None;
            }
            let key = self.fold(&entry.name);
            let path = dir.join(&*entry.name);
            let status = if let Some(tracked) = folder.files.get(&key) {
                self.file(&path, entry, tracked)
            } else if let Some(known) = folder.folders.get(&key) {
                if entry.kind == EntryKind::Dir {
                    self.folder(tree, &join(below, &key), &path, *known)
                } else {
                    None
                }
            } else {
                let inner = match folder.submodules.get(&key) {
                    Some(submodule) if may_be_top(entry) => {
                        self.submodule(&path, submodule).map(Some)
                    }
                    Some(submodule) => Ok(Some(Inner::Is(submodule.status))),
                    None => self.another(&path, entry),
                };
                match inner {
                    Ok(Some(Inner::Is(status))) => status,
                    Ok(Some(Inner::Absent)) => None,
                    Ok(None) => untracked(&path, entry).then_some(VcsStatus::Untracked),
                    Err(Unread) => {
                        scan.unread.push(Arc::clone(&entry.name));
                        None
                    }
                }
            };
            // Cut short, it says nothing.
            if (self.stale)() {
                return None;
            }
            if let Some(status) = status {
                told(Told::Is(&entry.name, status));
                scan.items.insert(Arc::clone(&entry.name), status);
            }
        }
        Some(())
    }
}

/// The worst the records alone tell of what is below `key`.
fn worst_recorded(tree: &Tree, key: &str) -> Option<VcsStatus> {
    let mut worst = None;
    let mut folders = vec![key.to_owned()];
    while let Some(key) = folders.pop() {
        let Some(folder) = tree.get(&key) else {
            continue;
        };
        for tracked in folder.files.values() {
            worst = worst.max(tracked.status);
        }
        for submodule in folder.submodules.values() {
            worst = worst.max(submodule.status);
        }
        for (name, known) in &folder.folders {
            worst = worst.max(*known);
            folders.push(join(&key, name));
        }
    }
    worst
}

/// What it means that an item isn't on the disk.
const fn missing(let_be: bool, left_out: bool) -> Missing {
    match (let_be, left_out) {
        (false, _) => Missing::Change,
        (true, true) => Missing::LeftOut,
        (true, false) => Missing::Unknown,
    }
}

/// What it means that the folder `key` isn't on the disk: the worst of what the records have in it.
fn missing_folder(tree: &Tree, key: &str) -> Missing {
    let mut worst = Missing::LeftOut;
    let mut folders = vec![key.to_owned()];
    while let Some(key) = folders.pop() {
        let Some(folder) = tree.get(&key) else {
            continue;
        };
        if folder.versioned {
            worst = worst.max(Missing::Unknown);
        }
        let files = folder.files.values().map(|one| (one.let_be, one.left_out));
        let submodules = folder.submodules.values();
        let submodules = submodules.map(|one| (one.let_be, one.left_out));
        for (let_be, left_out) in files.chain(submodules) {
            worst = worst.max(missing(let_be, left_out));
        }
        if worst == Missing::Change {
            break;
        }
        folders.extend(folder.folders.keys().map(|name| join(&key, name)));
    }
    worst
}

/// Hashes content as a [`Recorded`] is hashed.
enum Hasher {
    Blob(git::BlobHasher),
    Plain(Sha1),
}

impl Hasher {
    fn new(like: Recorded, size: u64) -> Self {
        match like {
            Recorded::Blob(oid) => Self::Blob(git::BlobHasher::new(oid, size)),
            Recorded::Plain(_) => Self::Plain(Sha1::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Blob(hasher) => hasher.update(bytes),
            Self::Plain(hasher) => hasher.update(bytes),
        }
    }

    fn finish(self) -> Recorded {
        match self {
            Self::Blob(hasher) => Recorded::Blob(hasher.finish()),
            Self::Plain(hasher) => Recorded::Plain(hasher.finalize().into()),
        }
    }
}
