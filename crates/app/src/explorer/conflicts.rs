// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Name conflicts of a copy or move, settled in Arke before anything runs, the way File Explorer
//! settles them, so Windows' "Replace or Skip Files" dialog never appears.
//!
//! - [`scan`] reads, on the job's background thread, what is in the destination: an item that
//!   meets a folder of its name and is a folder too merges into it without a question, and the
//!   names inside are checked the same way, at any depth. A link to a folder there (a junction or
//!   symlink, as tools that share folders make) counts as that folder, as in File Explorer, unless
//!   it points at the folder being copied or moved or around it (#713); a link being copied or
//!   moved is the link itself and is never merged. Every other item whose name is taken is
//!   a [`Conflict`]: a file against a file can be kept as both, replaced or skipped; a file
//!   against a folder (or anything with a link) only kept as both or skipped. A copy into the
//!   item's own folder keeps both without asking; a move into it has nothing to do.
//! - The user answers in one dialog for the whole operation (`conflict_dialog.rs`), one
//!   [`Choice`] per conflict, and [`settle`] turns the answers into a [`SettledOp`]: where every
//!   item lands. A folder that merges is never handed to the copy engine itself, only its items,
//!   each into the folder of the same name, so each one lands as it was decided.
//! - The platform layer refuses any target taken by something other than the files the user
//!   chose to replace, as they were listed ([`crate::shell::Seen`]): what appears or changes after
//!   the scan is reported, never written over.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use arke_core::fs::Fs;
use arke_core::path::{is_within, key as path_key};
use arke_core::site::off_disk;
use arke_core::{Entry, EntryKind};

use super::AppEvent;
use crate::shell::{FileOp, Landing, OpOutcome, OpProgress, Placed, Seen, SettledOp};

/// What the user chose for one conflicting item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Choice {
    /// It lands under a free name ("a (2).txt"), beside what is there.
    KeepBoth,
    /// It replaces the file of its name.
    Replace,
    /// It stays where it is.
    Skip,
}

impl Choice {
    /// The choices in the order the dialog shows them.
    pub(crate) const ALL: [Self; 3] = [Self::KeepBoth, Self::Replace, Self::Skip];
}

/// One side of a conflict, as listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Side {
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
}

impl Side {
    fn of(entry: &Entry) -> Self {
        Self {
            is_dir: entry.is_dir_like(),
            size: entry.size,
            modified: entry.modified,
        }
    }

    /// An item that couldn't be read: shown as a file with nothing known about it.
    const UNKNOWN: Self = Self {
        is_dir: false,
        size: 0,
        modified: None,
    };
}

/// An item whose name is taken where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflict {
    /// The item being copied or moved.
    pub(crate) source: PathBuf,
    /// Its place from the destination: its name, or `Docs\a.txt` inside a folder that merges.
    pub(crate) rel: Arc<str>,
    /// The item being copied or moved, and what has its name there.
    pub(crate) incoming: Side,
    pub(crate) existing: Side,
    /// Both are files, so the item may replace what is there. A file against a folder, a link,
    /// or another item of the same operation can only be kept as both or skipped.
    pub(crate) replaceable: bool,
}

impl Conflict {
    /// Whether `choice` can be made for it.
    pub(crate) fn allows(&self, choice: Choice) -> bool {
        choice != Choice::Replace || self.replaceable
    }

    /// Which side is newer: `Some(true)` the item being copied or moved, `Some(false)` what is
    /// there, `None` when they are as old or either time is unknown.
    pub(crate) fn incoming_newer(&self) -> Option<bool> {
        let (incoming, existing) = (self.incoming.modified?, self.existing.modified?);
        (incoming != existing).then_some(incoming > existing)
    }
}

/// Where one item of the operation goes, as the scan found it.
#[derive(Clone, Debug)]
enum Node {
    /// Into `folder` under its own name, which nothing there has.
    Free { source: PathBuf, folder: PathBuf },
    /// A copy into its own folder, beside itself.
    Duplicate { source: PathBuf, folder: PathBuf },
    /// Its name is taken in `folder`: conflict `ix`, settled by the user's choice.
    Asked { ix: usize, folder: PathBuf },
    /// A folder that meets a folder of its name: its items go into that folder.
    Merge {
        source: PathBuf,
        children: Vec<Self>,
    },
}

/// What a copy or move meets in its destination ([`scan`]).
#[derive(Debug)]
pub(crate) struct Scan {
    /// The operation as asked.
    pub(crate) op: FileOp,
    nodes: Vec<Node>,
    /// The items whose names are taken, in the order found.
    pub(crate) conflicts: Vec<Conflict>,
    /// Some folder merges into a folder of the same name.
    pub(crate) merges: bool,
    /// The names in each folder items land in (by [`arke_core::path::key`]), lowercased: what is
    /// there and what the operation puts there under the items' own names.
    taken: HashMap<String, HashSet<String>>,
}

impl Scan {
    /// What happens to conflict `ix` with the user's `choices` (one per conflict, in order): the
    /// answer when it is there and the conflict allows it, else Keep both. `None` when there is
    /// no such conflict. The one place that turns an answer into a decision, for [`settle`] and
    /// for the log alike.
    fn choice(&self, ix: usize, choices: &[Choice]) -> Option<Choice> {
        let conflict = self.conflicts.get(ix)?;
        Some(
            choices
                .get(ix)
                .copied()
                .filter(|c| conflict.allows(*c))
                .unwrap_or(Choice::KeepBoth),
        )
    }

    /// One line for the log with how many conflicts each choice settles, and how many answers
    /// asked for Replace where it isn't offered: they were kept as both.
    fn describe(&self, choices: &[Choice]) -> String {
        let (mut both, mut replace, mut skip, mut refused) = (0, 0, 0, 0);
        for (ix, conflict) in self.conflicts.iter().enumerate() {
            match self.choice(ix, choices) {
                Some(Choice::Replace) => replace += 1,
                Some(Choice::Skip) => skip += 1,
                _ => both += 1,
            }
            if choices.get(ix) == Some(&Choice::Replace) && !conflict.replaceable {
                refused += 1;
            }
        }
        format!(
            "name conflicts settled: {both} keep both, {replace} replace, {skip} skip \
             ({refused} asked to replace where that isn't offered)"
        )
    }
}

/// What a folder holds, by name as the folder matches names: whatever their case on Windows, as
/// written on most Linux file systems ([`Fs::folds_case`]), where `a.txt` and `A.TXT` are two
/// items and a copy of one must never replace the other.
#[derive(Default)]
pub(super) struct Listing {
    folds: bool,
    entries: HashMap<String, Entry>,
}

impl Listing {
    /// An empty folder that matches names as `folder` does.
    fn empty(fs: &dyn Fs, folder: &Path) -> Self {
        Self {
            folds: fs.folds_case(folder),
            entries: HashMap::new(),
        }
    }

    /// `name` as the folder matches it.
    fn key(&self, name: &str) -> String {
        if self.folds {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    /// The item there that `name` would land on.
    pub(super) fn get(&self, name: &str) -> Option<&Entry> {
        self.entries.get(&self.key(name))
    }

    /// The names there, lowercased, as [`Scan::taken`] holds them.
    pub(super) fn lowered(&self) -> impl Iterator<Item = String> + '_ {
        self.entries.values().map(|e| e.name.to_lowercase())
    }
}

/// The items in `folder` by name; `None` when it can't be read. Background thread.
pub(super) fn listing(fs: &dyn Fs, folder: &Path) -> Option<Listing> {
    let entries = fs.read_dir(folder).ok()?;
    let mut out = Listing::empty(fs, folder);
    for entry in entries {
        let entry = entry.ok()?;
        out.entries.insert(out.key(&entry.name), entry);
    }
    Some(out)
}

/// The items of `folder`, hidden ones too, in name order. Background thread.
pub(super) fn items(fs: &dyn Fs, folder: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = fs.read_dir(folder)?.collect::<std::io::Result<_>>()?;
    entries.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    Ok(entries)
}

/// Whether two items of the same name merge: the item is a plain folder (a link being copied or
/// moved is the link, never what it points at) and what is there is a folder or a link to one.
/// Users see both as folders, so a link there must not turn the row into a question (#713).
fn merges(incoming: &Entry, existing: &Entry) -> bool {
    incoming.kind == EntryKind::Dir && existing.is_dir_like()
}

/// Whether the items of the folder `source` may go into `target`, which holds `existing`: always
/// for a folder. A link only when where it points is known and is neither `source`, inside it nor
/// around it: the items would land on themselves or inside themselves.
fn may_enter(fs: &dyn Fs, source: &Path, target: &Path, existing: &Entry) -> bool {
    existing.kind == EntryKind::Dir
        || fs
            .read_link(target)
            .is_ok_and(|points| !is_within(&points, source) && !is_within(source, &points))
}

/// Whether the items of the folder `source` can go into the folder `target`, whose name it was to
/// get (#2150), as two folders of the same name merge. Only on the disk: a folder on a server or
/// in an archive isn't taken away once it is empty. Background thread.
pub(super) fn can_merge(fs: &dyn Fs, source: &Path, target: &Path) -> bool {
    if off_disk(source) || off_disk(target) {
        return false;
    }
    let (Ok(incoming), Ok(existing)) = (fs.stat(source), fs.stat(target)) else {
        return false;
    };
    merges(&incoming, &existing) && may_enter(fs, source, target, &existing)
}

/// The scan in progress.
struct Scanner<'a> {
    fs: &'a dyn Fs,
    cancel: &'a AtomicBool,
    conflicts: Vec<Conflict>,
    merges: bool,
    taken: HashMap<String, HashSet<String>>,
}

impl Scanner<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Notes a conflict and returns its node.
    fn ask(&mut self, conflict: Conflict, folder: &Path) -> Node {
        self.conflicts.push(conflict);
        Node::Asked {
            ix: self.conflicts.len() - 1,
            folder: folder.to_path_buf(),
        }
    }

    /// `name` is put into `folder` under its own name.
    fn take(&mut self, folder: &Path, name: &str) {
        self.taken
            .entry(path_key(folder))
            .or_default()
            .insert(name.to_lowercase());
    }

    /// Where `incoming`, the item `source` with its path `rel` from the destination, goes in
    /// `folder`, which holds `existing` of the same name. `None` when cancelled.
    fn meet(
        &mut self,
        source: &Path,
        rel: &str,
        incoming: &Entry,
        existing: &Entry,
        folder: &Path,
    ) -> Option<Node> {
        let target = folder.join(&*existing.name);
        if merges(incoming, existing) && may_enter(self.fs, source, &target, existing) {
            // Both folders must be read to know what meets what inside; one that can't be read
            // is asked about as a whole instead (kept as both or skipped).
            if let (Some(there), Ok(inside)) = (listing(self.fs, &target), items(self.fs, source)) {
                self.merges = true;
                let children = self.merge(source, &target, rel, &there, &inside)?;
                return Some(Node::Merge {
                    source: source.to_path_buf(),
                    children,
                });
            }
        }
        let (incoming, existing) = (Side::of(incoming), Side::of(existing));
        let conflict = Conflict {
            source: source.to_path_buf(),
            rel: Arc::from(rel),
            incoming,
            existing,
            // Replacing is allowed only while the file there is the one listed, which takes
            // knowing when it was last written. Some programs give what they zip no date, and
            // some devices and servers give none either: the size has to do then, and the file is
            // looked at once more before it is replaced.
            replaceable: !incoming.is_dir
                && !existing.is_dir
                && (existing.modified.is_some() || off_disk(folder)),
        };
        Some(self.ask(conflict, folder))
    }

    /// The items of the folder `source` (listed as `inside`) going into the folder `target` of
    /// the same name (holding `there`). `None` when cancelled.
    fn merge(
        &mut self,
        source: &Path,
        target: &Path,
        rel: &str,
        there: &Listing,
        inside: &[Entry],
    ) -> Option<Vec<Node>> {
        self.taken
            .entry(path_key(target))
            .or_default()
            .extend(there.lowered());
        let mut nodes = Vec::with_capacity(inside.len());
        for entry in inside {
            if self.cancelled() {
                return None;
            }
            let child = source.join(&*entry.name);
            let child_rel = Path::new(rel).join(&*entry.name);
            let child_rel = child_rel.to_string_lossy();
            match there.get(&entry.name) {
                None => {
                    self.take(target, &entry.name);
                    nodes.push(Node::Free {
                        source: child,
                        folder: target.to_path_buf(),
                    });
                }
                Some(existing) => {
                    nodes.push(self.meet(&child, &child_rel, entry, existing, target)?);
                }
            }
        }
        Some(nodes)
    }
}

/// Reads what `op` (a copy or move) meets in its destination, at every depth where folders
/// merge. Background thread: it lists folders. `None` when `cancel` was set meanwhile. A
/// destination that can't be read counts as empty: whatever turns out to be taken there is
/// refused when the operation runs, never replaced.
pub(crate) fn scan(fs: &dyn Fs, op: &FileOp, cancel: &AtomicBool) -> Option<Scan> {
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = op else {
        return Some(Scan {
            op: op.clone(),
            nodes: Vec::new(),
            conflicts: Vec::new(),
            merges: false,
            taken: HashMap::new(),
        });
    };
    let is_copy = matches!(op, FileOp::Copy { .. });
    let home = path_key(dest);
    let there = listing(fs, dest).unwrap_or_else(|| Listing::empty(fs, dest));
    let mut scanner = Scanner {
        fs,
        cancel,
        conflicts: Vec::new(),
        merges: false,
        taken: HashMap::from([(home.clone(), there.lowered().collect())]),
    };
    // What earlier items of this operation put into the destination, by name as it matches them.
    let mut given: HashMap<String, Side> = HashMap::new();
    let mut nodes = Vec::new();
    for source in sources {
        if scanner.cancelled() {
            return None;
        }
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let own = source.parent().is_some_and(|p| path_key(p) == home);
        if own {
            // Into its own folder: a copy keeps both, a move has nothing to do.
            if is_copy {
                nodes.push(Node::Duplicate {
                    source: source.clone(),
                    folder: dest.clone(),
                });
            }
            continue;
        }
        let entry = fs.stat(source).ok();
        let side = entry.as_ref().map_or(Side::UNKNOWN, Side::of);
        let key = there.key(&name);
        if let Some(earlier) = given.get(&key).copied() {
            // Another item of this operation takes the name first.
            let conflict = Conflict {
                source: source.clone(),
                rel: Arc::from(name.as_str()),
                incoming: side,
                existing: earlier,
                replaceable: false,
            };
            nodes.push(scanner.ask(conflict, dest));
            continue;
        }
        given.insert(key, side);
        match (there.get(&name), &entry) {
            (None, _) => {
                scanner.take(dest, &name);
                nodes.push(Node::Free {
                    source: source.clone(),
                    folder: dest.clone(),
                });
            }
            (Some(existing), Some(entry)) => {
                nodes.push(scanner.meet(source, &name, entry, existing, dest)?);
            }
            // The item can't be read: asked about as a whole, kept as both or skipped.
            (Some(existing), None) => {
                let conflict = Conflict {
                    source: source.clone(),
                    rel: Arc::from(name.as_str()),
                    incoming: side,
                    existing: Side::of(existing),
                    replaceable: false,
                };
                nodes.push(scanner.ask(conflict, dest));
            }
        }
    }
    Some(Scan {
        op: op.clone(),
        nodes,
        conflicts: scanner.conflicts,
        merges: scanner.merges,
        taken: scanner.taken,
    })
}

/// Where every item of the scanned operation lands with `choices` (one per conflict, in order;
/// a missing one, or one a conflict doesn't allow, is Keep both). Keep both names are free in
/// their folder and unique across the operation. `None` when nothing is left to do (everything
/// skipped, or a move into its own folder); a move of folders with nothing but folders in them,
/// all there already, still has those to take away.
pub(crate) fn settle(scan: &Scan, choices: &[Choice]) -> Option<SettledOp> {
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = &scan.op else {
        return Some(SettledOp::plain(scan.op.clone()));
    };
    let mut settling = Settling {
        scan,
        choices,
        is_move: matches!(scan.op, FileOp::Move { .. }),
        taken: scan.taken.clone(),
        items: Vec::new(),
        replaced: Vec::new(),
        emptied: Vec::new(),
    };
    // The top-level items that go anywhere, for the operation's own list of sources.
    let mut kept: HashSet<String> = HashSet::new();
    for node in &scan.nodes {
        if let Some(source) = settling.place(node) {
            kept.insert(path_key(source));
        }
    }
    if settling.items.is_empty() && (settling.emptied.is_empty() || !scan.conflicts.is_empty()) {
        return None;
    }
    let sources: Vec<PathBuf> = sources
        .iter()
        .filter(|s| kept.contains(&path_key(s)))
        .cloned()
        .collect();
    let dest = dest.clone();
    let op = if settling.is_move {
        FileOp::Move { sources, dest }
    } else {
        FileOp::Copy { sources, dest }
    };
    Some(SettledOp {
        op,
        items: settling.items,
        replaced: settling.replaced,
        emptied: settling.emptied,
        drop_properties: false,
    })
}

/// [`settle`] in progress.
struct Settling<'a> {
    scan: &'a Scan,
    choices: &'a [Choice],
    is_move: bool,
    taken: HashMap<String, HashSet<String>>,
    items: Vec<Placed>,
    replaced: Vec<Seen>,
    emptied: Vec<PathBuf>,
}

impl<'a> Settling<'a> {
    /// Places `node` and what is inside it; returns its source unless it was skipped.
    fn place(&mut self, node: &'a Node) -> Option<&'a Path> {
        let scan: &'a Scan = self.scan;
        let placed = |source: &Path, folder: &Path, landing: Landing| Placed {
            source: source.to_path_buf(),
            folder: folder.to_path_buf(),
            landing,
        };
        match node {
            Node::Free { source, folder } => {
                self.items.push(placed(source, folder, Landing::Free));
                Some(source.as_path())
            }
            Node::Duplicate { source, folder } => {
                self.items.push(placed(source, folder, Landing::Duplicate));
                Some(source.as_path())
            }
            Node::Asked { ix, folder } => {
                let conflict = scan.conflicts.get(*ix)?;
                let choice = scan.choice(*ix, self.choices)?;
                let source = conflict.source.as_path();
                let name = source.file_name()?.to_string_lossy().into_owned();
                match choice {
                    Choice::Skip => return None,
                    Choice::KeepBoth => {
                        let names = self.taken.entry(path_key(folder)).or_default();
                        let free =
                            crate::remote_shell::free_name(&name, conflict.incoming.is_dir, names);
                        names.insert(free.to_lowercase());
                        self.items
                            .push(placed(source, folder, Landing::Renamed(free)));
                    }
                    Choice::Replace => {
                        self.items.push(placed(source, folder, Landing::Replaces));
                        self.replaced.push(Seen {
                            path: folder.join(&name),
                            size: conflict.existing.size,
                            modified: conflict.existing.modified,
                        });
                    }
                }
                Some(source)
            }
            Node::Merge { source, children } => {
                for child in children {
                    self.place(child);
                }
                if self.is_move {
                    // After its items: the deepest folders come first.
                    self.emptied.push(source.clone());
                }
                Some(source.as_path())
            }
        }
    }
}

/// What a job asks the user about the names taken in its destination (`AppEvent::ConflictAsk`),
/// and where the answer goes: the choices, or `None` for Cancel.
pub(crate) struct Ask {
    pub(crate) scan: Arc<Scan>,
    /// The job's progress: its Cancel in the operation center closes the dialog too.
    pub(crate) progress: Arc<OpProgress>,
    pub(crate) reply: flume::Sender<Option<Vec<Choice>>>,
}

/// What the user chose for each conflict a job asked about, with the conflict as it was then.
pub(crate) type Answers = Vec<(Conflict, Choice)>;

/// The choices for `conflicts` when every one of them was answered before, exactly as it is now
/// (same item, same place, both sides as they were): a job run again as administrator settles
/// them as the user said instead of asking again (#586). `None` when any is new or has changed.
fn answered_before(conflicts: &[Conflict], earlier: &[(Conflict, Choice)]) -> Option<Vec<Choice>> {
    conflicts
        .iter()
        .map(|c| {
            earlier
                .iter()
                .find(|(before, _)| before == c)
                .map(|(_, choice)| *choice)
        })
        .collect()
}

/// How often a job waiting for the user's answer looks at its Cancel.
const ANSWER_POLL: Duration = Duration::from_millis(50);

/// Settles the name conflicts of `op` (a copy or move) before it runs, on the job's own thread:
/// reads the destination (the job's progress says it is checking), and when names are taken,
/// asks the user through `ask` and waits for the answer, unless `earlier` already holds the
/// answer to each of them ([`answered_before`]). `Err` when the user or the job's Cancel stopped
/// it; `Ok(None)` when nothing is left to do. Background thread.
pub(crate) fn settle_with_user(
    op: &FileOp,
    fs: &dyn Fs,
    progress: &Arc<OpProgress>,
    ask: &flume::Sender<AppEvent>,
    earlier: &[(Conflict, Choice)],
) -> Result<Option<SettledOp>, OpOutcome> {
    progress.checking.store(true, Ordering::Relaxed);
    let started = std::time::Instant::now();
    let scanned = scan(fs, op, &progress.cancel);
    progress.checking.store(false, Ordering::Relaxed);
    let scan = Arc::new(scanned.ok_or(OpOutcome::Cancelled)?);
    log::info!(
        "{} name conflicts found in {:?}",
        scan.conflicts.len(),
        started.elapsed()
    );
    if scan.conflicts.is_empty() {
        return Ok(settle(&scan, &[]));
    }
    if let Some(choices) = answered_before(&scan.conflicts, earlier) {
        log::info!("{}", scan.describe(&choices));
        return Ok(settle(&scan, &choices));
    }
    let (reply, answer) = flume::bounded(1);
    let question = AppEvent::ConflictAsk(Box::new(Ask {
        scan: Arc::clone(&scan),
        progress: Arc::clone(progress),
        reply,
    }));
    let choices = ask_user(ask, question, &answer, progress)
        .flatten()
        .ok_or(OpOutcome::Cancelled)?;
    log::info!("{}", scan.describe(&choices));
    Ok(settle(&scan, &choices))
}

/// Puts a job's `question` to the user, through `ask`, and waits for what comes back on `answer`;
/// the job's card says so meanwhile. Asked in another window when the tab is gone. `None` when the
/// job was cancelled in the operation center, the dialog went away unanswered, or nobody is left
/// to ask. Background thread.
pub(super) fn ask_user<T: 'static>(
    ask: &flume::Sender<AppEvent>,
    question: AppEvent,
    answer: &flume::Receiver<T>,
    progress: &OpProgress,
) -> Option<T> {
    progress.asking.store(true, Ordering::Relaxed);
    let answer = if crate::finish_first::deliver(ask, question) {
        loop {
            match answer.recv_timeout(ANSWER_POLL) {
                Ok(answer) => break Some(answer),
                Err(flume::RecvTimeoutError::Timeout)
                    if !progress.cancel.load(Ordering::Relaxed) => {}
                Err(_) => break None,
            }
        }
    } else {
        None
    };
    progress.asking.store(false, Ordering::Relaxed);
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fake::FakeFs;

    fn file(name: &str, size: u64, at: u64) -> Entry {
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
        Entry::new(name, EntryKind::File, size, Some(modified), 0)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    fn copy(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Copy {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    fn moving(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Move {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    fn scanned(fs: &FakeFs, op: &FileOp) -> Scan {
        scan(fs, op, &AtomicBool::new(false)).unwrap()
    }

    fn placed(source: &str, folder: &str, landing: Landing) -> Placed {
        Placed {
            source: PathBuf::from(source),
            folder: PathBuf::from(folder),
            landing,
        }
    }

    fn rels(scan: &Scan) -> Vec<&str> {
        scan.conflicts.iter().map(|c| &*c.rel).collect()
    }

    /// Two folders: `src` with a file, a file in conflict, a folder that merges (with a file in
    /// conflict two levels down, one free, and a file against a folder) and a file against a
    /// folder; `dst` with what they meet.
    fn tree() -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\src",
            vec![
                file("free.txt", 1, 10),
                file("a.txt", 5, 20),
                dir("Docs"),
                file("Report", 3, 10),
            ],
        );
        fs.insert_dir(
            r"C:\src\Docs",
            vec![dir("sub"), file("new.txt", 1, 10), file("pics", 1, 10)],
        );
        fs.insert_dir(r"C:\src\Docs\sub", vec![file("deep.txt", 9, 30)]);
        fs.insert_dir(
            r"C:\dst",
            vec![
                file("A.TXT", 4, 10),
                dir("docs"),
                dir("Report"),
                file("a (2).txt", 1, 1),
            ],
        );
        fs.insert_dir(r"C:\dst\docs", vec![dir("Sub"), dir("pics")]);
        fs.insert_dir(r"C:\dst\docs\Sub", vec![file("deep.txt", 9, 10)]);
        fs
    }

    /// A folder meeting a folder of its name merges without a question, and what meets inside it
    /// is asked about at any depth with its path; a file against a folder can't be replaced;
    /// free items aren't asked about.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn folders_merge_and_conflicts_inside_them_are_asked() {
        let fs = tree();
        let op = copy(
            &[
                r"C:\src\free.txt",
                r"C:\src\a.txt",
                r"C:\src\Docs",
                r"C:\src\Report",
            ],
            r"C:\dst",
        );
        let scan = scanned(&fs, &op);
        assert!(scan.merges);
        assert_eq!(
            rels(&scan),
            ["a.txt", r"Docs\pics", r"Docs\sub\deep.txt", "Report"]
        );
        let replaceable: Vec<bool> = scan.conflicts.iter().map(|c| c.replaceable).collect();
        assert_eq!(replaceable, [true, false, true, false]);
        let a = &scan.conflicts[0];
        assert_eq!(a.incoming_newer(), Some(true));
        assert!(a.allows(Choice::Replace));
        assert_eq!(scan.conflicts[2].incoming_newer(), Some(true));
        assert!(!scan.conflicts[1].allows(Choice::Replace));
        assert!(scan.conflicts[1].allows(Choice::KeepBoth));
    }

    /// Each answer lands as chosen: Keep both under a name free in its folder and unique in the
    /// whole operation, Replace on the file the user saw, Skip left out. Inside a merging folder
    /// the items are placed one by one into the folder they merge with.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn each_choice_reaches_the_engine_as_its_landing() {
        let fs = tree();
        let op = copy(
            &[
                r"C:\src\free.txt",
                r"C:\src\a.txt",
                r"C:\src\Docs",
                r"C:\src\Report",
            ],
            r"C:\dst",
        );
        let scan = scanned(&fs, &op);
        let settled = settle(
            &scan,
            &[
                Choice::KeepBoth,
                Choice::KeepBoth,
                Choice::Replace,
                Choice::Skip,
            ],
        )
        .unwrap();
        assert_eq!(
            settled.items,
            [
                placed(r"C:\src\free.txt", r"C:\dst", Landing::Free),
                // "a (2).txt" is taken there already.
                placed(
                    r"C:\src\a.txt",
                    r"C:\dst",
                    Landing::Renamed("a (3).txt".into())
                ),
                placed(r"C:\src\Docs\new.txt", r"C:\dst\docs", Landing::Free),
                placed(
                    r"C:\src\Docs\pics",
                    r"C:\dst\docs",
                    Landing::Renamed("pics (2)".into())
                ),
                placed(
                    r"C:\src\Docs\sub\deep.txt",
                    r"C:\dst\docs\Sub",
                    Landing::Replaces
                ),
            ]
        );
        assert_eq!(
            settled.replaced,
            [Seen {
                path: PathBuf::from(r"C:\dst\docs\Sub\deep.txt"),
                size: 9,
                modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10)),
            }]
        );
        assert_eq!(
            settled.op,
            copy(
                &[r"C:\src\free.txt", r"C:\src\a.txt", r"C:\src\Docs"],
                r"C:\dst"
            ),
            "the skipped item is left out"
        );
        assert!(settled.emptied.is_empty(), "a copy empties nothing");
    }

    /// Replace for a file against a folder isn't allowed: it is kept as both instead. A missing
    /// answer is Keep both too, so nothing is ever replaced without a choice.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn replace_is_never_made_where_it_isnt_offered() {
        let fs = tree();
        let op = copy(&[r"C:\src\Report"], r"C:\dst");
        let scan = scanned(&fs, &op);
        let settled = settle(&scan, &[Choice::Replace]).unwrap();
        assert_eq!(
            settled.items,
            [placed(
                r"C:\src\Report",
                r"C:\dst",
                Landing::Renamed("Report (2)".into())
            )]
        );
        assert!(settled.replaced.is_empty());
        let op = copy(&[r"C:\src\a.txt"], r"C:\dst");
        let unanswered = settle(&scanned(&fs, &op), &[]).unwrap();
        assert_eq!(
            unanswered.items[0].landing,
            Landing::Renamed("a (3).txt".into())
        );
    }

    /// A move that merges removes the folders it emptied afterwards, deepest first; Skip on
    /// everything leaves nothing to run.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_merging_move_lists_the_folders_it_empties() {
        let fs = tree();
        let op = moving(&[r"C:\src\Docs"], r"C:\dst");
        let scan = scanned(&fs, &op);
        assert_eq!(rels(&scan), [r"Docs\pics", r"Docs\sub\deep.txt"]);
        let settled = settle(&scan, &[Choice::Skip, Choice::Replace]).unwrap();
        assert_eq!(
            settled.emptied,
            [
                PathBuf::from(r"C:\src\Docs\sub"),
                PathBuf::from(r"C:\src\Docs")
            ]
        );
        assert!(settled.is_move());
        let op = moving(&[r"C:\src\a.txt"], r"C:\dst");
        assert_eq!(settle(&scanned(&fs, &op), &[Choice::Skip]), None);
    }

    /// A copy into the item's own folder keeps both without asking; a move into it has nothing to
    /// do. Two items of the same name in one operation: the second is asked about.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn own_folder_and_same_names_within_the_operation() {
        let fs = tree();
        let own = copy(&[r"C:\DST\A.TXT"], r"C:\dst");
        let scan = scanned(&fs, &own);
        assert!(scan.conflicts.is_empty());
        assert_eq!(
            settle(&scan, &[]).unwrap().items,
            [placed(r"C:\DST\A.TXT", r"C:\dst", Landing::Duplicate)]
        );
        let back = moving(&[r"C:\dst\A.TXT"], r"C:\DST");
        let scan = scanned(&fs, &back);
        assert!(scan.conflicts.is_empty());
        assert_eq!(settle(&scan, &[]), None);

        fs.insert_dir(r"C:\other", vec![file("free.txt", 2, 10)]);
        let twice = copy(&[r"C:\src\free.txt", r"C:\other\free.txt"], r"C:\dst");
        let scan = scanned(&fs, &twice);
        assert_eq!(rels(&scan), ["free.txt"]);
        assert!(!scan.conflicts[0].replaceable);
        let settled = settle(&scan, &[Choice::KeepBoth]).unwrap();
        assert_eq!(
            settled.items[1].landing,
            Landing::Renamed("free (2).txt".into())
        );
    }

    /// Where the destination tells case apart, as most Linux file systems do, `a.txt` and `A.TXT`
    /// are two items: nothing is asked, so Replace can never remove the other one. A folder only
    /// merges into the folder spelled the same, and two items of the operation whose names differ
    /// in case both land. Keep both still picks a name no item there has in any case.
    #[test]
    fn names_differing_in_case_are_two_items_where_case_counts() {
        let fs = FakeFs::new();
        fs.set_folds_case(false);
        fs.insert_dir("/src", vec![file("a.txt", 5, 20), dir("Docs")]);
        fs.insert_dir("/src/Docs", vec![file("new.txt", 1, 10)]);
        fs.insert_dir("/other", vec![file("A.TXT", 2, 10)]);
        fs.insert_dir("/dst/docs", Vec::new());
        fs.insert_dir(
            "/dst",
            vec![file("A.TXT", 4, 10), dir("docs"), file("a (2).txt", 1, 1)],
        );
        let op = copy(&["/src/a.txt", "/src/Docs", "/other/A.TXT"], "/dst");
        let scan = scanned(&fs, &op);
        assert_eq!(rels(&scan), ["A.TXT"]);
        assert!(!scan.merges);
        let settled = settle(&scan, &[Choice::KeepBoth]).unwrap();
        assert_eq!(
            settled.items,
            [
                placed("/src/a.txt", "/dst", Landing::Free),
                placed("/src/Docs", "/dst", Landing::Free),
                placed("/other/A.TXT", "/dst", Landing::Renamed("A (3).TXT".into())),
            ]
        );
        // Where case doesn't count, the same copy meets both, and the folder merges.
        fs.set_folds_case(true);
        let scan = scanned(&fs, &op);
        assert_eq!(rels(&scan), ["a.txt", "A.TXT"]);
        assert!(scan.merges);
    }

    /// Thousands of conflicts are found and settled, each to a name of its own.
    #[test]
    fn thousands_of_conflicts_get_names_of_their_own() {
        let fs = FakeFs::new();
        let names: Vec<String> = (0..3000).map(|i| format!("f{i}.txt")).collect();
        fs.insert_dir(
            r"C:\big",
            names.iter().map(|n| file(n, 1, 10)).collect::<Vec<_>>(),
        );
        fs.insert_dir(
            r"C:\to",
            names.iter().map(|n| file(n, 1, 10)).collect::<Vec<_>>(),
        );
        let sources: Vec<String> = names
            .iter()
            .map(|n| Path::new(r"C:\big").join(n).to_string_lossy().into_owned())
            .collect();
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        let scan = scanned(&fs, &copy(&sources, r"C:\to"));
        assert_eq!(scan.conflicts.len(), 3000);
        let settled = settle(&scan, &[Choice::KeepBoth; 3000]).unwrap();
        let unique: HashSet<String> = settled
            .items
            .iter()
            .filter_map(|p| p.new_name().map(str::to_lowercase))
            .collect();
        assert_eq!(unique.len(), 3000);
    }

    fn dir_link(name: &str) -> Entry {
        Entry::new(name, EntryKind::Link { is_dir: true }, 0, None, 0)
    }

    /// `C:\src\Skill` with two files, and `C:\dst\Skill`, a junction to `C:\store\Skill` holding
    /// one of them.
    fn linked_tree() -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\src", vec![dir("Skill"), dir_link("Shared")]);
        fs.insert_dir(
            r"C:\src\Skill",
            vec![file("SKILL.md", 2, 20), file("new.md", 1, 10)],
        );
        fs.insert_dir(r"C:\dst", vec![dir_link("Skill"), dir("Shared")]);
        // A listing through a junction shows what it points at.
        fs.insert_dir(r"C:\dst\Skill", vec![file("SKILL.md", 1, 10)]);
        fs.insert_link(r"C:\dst\Skill", r"C:\store\Skill");
        fs
    }

    /// A folder meeting a link to a folder merges into it like into a folder (#713): only the file
    /// of the same name inside is asked about, and it may be replaced.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_folder_merges_into_a_link_to_a_folder() {
        let fs = linked_tree();
        let op = moving(&[r"C:\src\Skill"], r"C:\dst");
        let scan = scanned(&fs, &op);
        assert!(scan.merges);
        assert_eq!(rels(&scan), [r"Skill\SKILL.md"]);
        assert!(scan.conflicts[0].replaceable);
        let settled = settle(&scan, &[Choice::Replace]).unwrap();
        assert_eq!(
            settled.items,
            [
                placed(r"C:\src\Skill\new.md", r"C:\dst\Skill", Landing::Free),
                placed(r"C:\src\Skill\SKILL.md", r"C:\dst\Skill", Landing::Replaces),
            ]
        );
        assert_eq!(
            settled.replaced[0].path,
            Path::new(r"C:\dst\Skill\SKILL.md")
        );
        assert_eq!(settled.emptied, [PathBuf::from(r"C:\src\Skill")]);
    }

    /// A link that points at the folder being moved, or one whose target can't be read, is not
    /// merged into: the items would land on themselves. A link being copied is the link itself,
    /// never merged either. Each is asked about as a whole, without Replace.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn links_that_cant_be_merged_are_asked_about_as_a_whole() {
        let fs = linked_tree();
        fs.insert_link(r"C:\dst\Skill", r"C:\SRC\Skill\");
        let scan = scanned(&fs, &moving(&[r"C:\src\Skill"], r"C:\dst"));
        assert!(!scan.merges);
        assert_eq!(rels(&scan), ["Skill"]);
        assert!(!scan.conflicts[0].allows(Choice::Replace));

        let fs = linked_tree();
        fs.insert_dir(r"C:\dst\Shared", vec![file("a.md", 1, 10)]);
        fs.insert_dir(r"C:\src\Shared", vec![file("a.md", 1, 10)]);
        let scan = scanned(&fs, &copy(&[r"C:\src\Shared"], r"C:\dst"));
        assert!(!scan.merges);
        assert_eq!(rels(&scan), ["Shared"]);
        assert!(!scan.conflicts[0].replaceable);

        let fs = FakeFs::new();
        fs.insert_dir(r"C:\src\Skill", vec![file("SKILL.md", 2, 20)]);
        fs.insert_dir(r"C:\dst", vec![dir_link("Skill")]);
        fs.insert_dir(r"C:\dst\Skill", vec![file("SKILL.md", 1, 10)]);
        let scan = scanned(&fs, &copy(&[r"C:\src\Skill"], r"C:\dst"));
        assert_eq!(rels(&scan), ["Skill"], "where the link points is unknown");
    }

    /// Which folders a folder can go into when it is given their name (#2150): a folder, or a link
    /// to one elsewhere; not a file, nothing, a link that leads back, or one off the disk. A link
    /// and a file go into nothing.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_folder_can_go_into_another_folder_only() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\r",
            vec![
                dir("alpha"),
                dir("beta"),
                dir_link("elsewhere"),
                dir_link("back"),
                dir_link("around"),
                dir_link("unknown"),
                file("file", 1, 1),
            ],
        );
        fs.insert_link(r"C:\r\elsewhere", r"C:\store");
        fs.insert_link(r"C:\r\back", r"C:\r\alpha\sub");
        fs.insert_link(r"C:\r\around", r"C:\r");
        let into = |source: &str, target: &str| {
            let folder = Path::new(r"C:\r");
            can_merge(&*fs, &folder.join(source), &folder.join(target))
        };
        assert!(into("alpha", "beta"));
        assert!(into("alpha", "elsewhere"));
        for target in ["back", "around", "unknown", "file", "nothing"] {
            assert!(!into("alpha", target), "{target}");
        }
        assert!(!into("elsewhere", "beta"), "a link is moved as itself");
        assert!(!into("file", "beta"));
        let phone = Path::new("mtp://phone/Internal");
        fs.insert_dir(phone, vec![dir("a"), dir("b")]);
        assert!(!can_merge(&*fs, &phone.join("a"), &phone.join("b")));
    }

    /// A move of a folder that holds only folders which are all there already has nothing to put
    /// anywhere, and still takes the folders away. Not when something in it was skipped, and a
    /// copy leaves them.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn folders_with_nothing_to_move_are_taken_away() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\src\Docs\sub", Vec::new());
        fs.insert_dir(r"C:\dst\Docs\sub", Vec::new());
        let settled = settle(&scanned(&fs, &moving(&[r"C:\src\Docs"], r"C:\dst")), &[]).unwrap();
        assert!(settled.items.is_empty());
        assert_eq!(
            settled.emptied,
            [r"C:\src\Docs\sub", r"C:\src\Docs"].map(PathBuf::from)
        );
        let copied = scanned(&fs, &copy(&[r"C:\src\Docs"], r"C:\dst"));
        assert!(settle(&copied, &[]).is_none());

        fs.insert_dir(r"C:\src\Docs", vec![file("a.txt", 1, 1)]);
        fs.insert_dir(r"C:\dst\Docs", vec![file("a.txt", 2, 2)]);
        let clash = scanned(&fs, &moving(&[r"C:\src\Docs"], r"C:\dst"));
        assert!(settle(&clash, &[Choice::Skip]).is_none());
    }

    /// A file on a device or server that dates nothing can still be replaced (#2281): its size
    /// stands in for the date. On a disk, a file without a date can't be, and a Replace asked for
    /// there is kept as both and said so in the log.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn replace_is_offered_on_a_device_that_dates_nothing() {
        let undated = |name: &str, size: u64| Entry::new(name, EntryKind::File, size, None, 0);
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\src", vec![file("a.txt", 5, 20)]);
        fs.insert_dir("mtp://phone/Internal/Download", vec![undated("a.txt", 4)]);
        fs.insert_dir(r"C:\dst", vec![undated("a.txt", 4)]);

        let there = scanned(
            &fs,
            &copy(&[r"C:\src\a.txt"], "mtp://phone/Internal/Download"),
        );
        assert!(there.conflicts[0].replaceable);
        assert_eq!(there.choice(0, &[Choice::Replace]), Some(Choice::Replace));
        assert!(
            there
                .describe(&[Choice::Replace])
                .contains("0 keep both, 1 replace")
        );

        let here = scanned(&fs, &copy(&[r"C:\src\a.txt"], r"C:\dst"));
        assert!(!here.conflicts[0].replaceable);
        assert_eq!(here.choice(0, &[Choice::Replace]), Some(Choice::KeepBoth));
        assert!(
            here.describe(&[Choice::Replace])
                .contains("1 keep both, 0 replace, 0 skip (1 asked")
        );
    }

    /// The scan stops when its job is cancelled.
    #[test]
    fn a_cancelled_scan_stops() {
        let fs = tree();
        let op = copy(&[r"C:\src\Docs"], r"C:\dst");
        assert!(scan(&*fs, &op, &AtomicBool::new(true)).is_none());
    }

    /// Answers from before settle the same conflicts again only while each is as it was: a
    /// conflict never answered, or whose file there changed since (size or time), is asked again.
    #[test]
    fn earlier_answers_hold_only_for_the_same_conflicts() {
        let conflict = |size: u64| Conflict {
            source: PathBuf::from(r"C:\src\a.txt"),
            rel: Arc::from("a.txt"),
            incoming: Side::of(&file("a.txt", 1, 10)),
            existing: Side::of(&file("a.txt", size, 20)),
            replaceable: true,
        };
        let earlier = vec![(conflict(7), Choice::Replace)];
        assert_eq!(
            answered_before(&[conflict(7)], &earlier),
            Some(vec![Choice::Replace])
        );
        assert_eq!(
            answered_before(&[conflict(8)], &earlier),
            None,
            "changed since"
        );
        let other = Conflict {
            source: PathBuf::from(r"C:\src\b.txt"),
            rel: Arc::from("b.txt"),
            ..conflict(7)
        };
        assert_eq!(
            answered_before(&[conflict(7), other], &earlier),
            None,
            "one is new"
        );
    }
}
