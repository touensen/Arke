// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Live directory watches for expanded local folders in the sidebar tree, active only while the
//! Arke window is in the foreground.
//!
//! Each watch goes through [`arke_core::Fs::watch_changes`], which registers with
//! [`arke_core::watches::registry`]: file operations that move, rename or delete a watched folder
//! (and drive eject requests) close the handle automatically and trigger a rescan when done.
//! When the window loses focus, all watches are dropped immediately; when it regains focus,
//! expanded local folders are refreshed once and watching resumes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::fs::{Change, ChangeEvent};
use gpui::{Context, Task};

use super::tree::Tree;
use crate::workspace::Workspace;

/// Maximum number of expanded sidebar folders watched concurrently per window.
const MAX_TREE_WATCHES: usize = 64;
/// Debounce window to coalesce rename pairs (old + new) and bursts of folder operations.
const RELIST_DEBOUNCE: Duration = Duration::from_millis(150);

enum WatchEntry {
    /// Background thread is opening the watch; `u64` matches the in-flight request.
    Starting(u64),
    /// Active watch guard; dropping it closes the watch without blocking the UI thread.
    Live(#[expect(dead_code, reason = "held for its Drop, which stops watching")] Box<dyn Send>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeWatchMsg {
    dir: PathBuf,
    has_dir_present: bool,
    removed: Vec<PathBuf>,
    has_unknown: bool,
    rescan: bool,
}

/// Manages active-window directory watchers for expanded local sidebar folders.
pub(in crate::workspace) struct TreeWatch {
    active: bool,
    watched: HashMap<PathBuf, WatchEntry>,
    next_token: u64,
    tx: flume::Sender<TreeWatchMsg>,
    rx: flume::Receiver<TreeWatchMsg>,
    event_task: Option<Task<()>>,
    pending_relist: HashSet<PathBuf>,
    debounce_task: Option<Task<()>>,
}

impl TreeWatch {
    /// Creates a new watcher manager with the window's initial active state.
    pub(in crate::workspace) fn new(active: bool) -> Self {
        let (tx, rx) = flume::unbounded();
        Self {
            active,
            watched: HashMap::new(),
            next_token: 1,
            tx,
            rx,
            event_task: None,
            pending_relist: HashSet::new(),
            debounce_task: None,
        }
    }
}

/// Cheap UI-thread pre-filter: skip remote/archive/network paths before spawning a watcher.
fn is_local_candidate(path: &Path) -> bool {
    !arke_core::site::off_disk(path) && !arke_core::fs::is_network_path(path)
}

/// Filters a raw [`ChangeEvent`] on the watcher thread so regular file writes (e.g. images/videos
/// being written in an expanded folder) never wake the UI thread.
fn classify_change_event(dir: PathBuf, event: ChangeEvent) -> Option<TreeWatchMsg> {
    match event {
        ChangeEvent::Rescan => Some(TreeWatchMsg {
            dir,
            has_dir_present: false,
            removed: Vec::new(),
            has_unknown: false,
            rescan: true,
        }),
        ChangeEvent::Changed(changes) => {
            let mut has_dir_present = false;
            let mut removed = Vec::new();
            let mut has_unknown = false;
            for change in changes {
                match change {
                    Change::Present(_, entry) if entry.is_dir_like() => {
                        has_dir_present = true;
                    }
                    Change::Present(_, _) => {}
                    Change::Removed(path) => removed.push(path),
                    Change::Unknown(_) => has_unknown = true,
                }
            }
            (has_dir_present || !removed.is_empty() || has_unknown).then_some(TreeWatchMsg {
                dir,
                has_dir_present,
                removed,
                has_unknown,
                rescan: false,
            })
        }
    }
}

/// Decides on the UI thread whether `msg` affects the subfolders currently shown for `msg.dir`.
fn needs_relist(tree: &Tree, msg: &TreeWatchMsg) -> bool {
    if !(tree.is_open(&msg.dir, false) || tree.is_open(&msg.dir, true)) {
        return false;
    }
    if msg.rescan || msg.has_dir_present || msg.has_unknown {
        return true;
    }
    let Some(Some(children)) = tree.children(&msg.dir) else {
        return false;
    };
    let removed_keys: HashSet<String> = msg
        .removed
        .iter()
        .map(|p| arke_core::path::key(p))
        .collect();
    children
        .iter()
        .any(|child| removed_keys.contains(&arke_core::path::key(child)))
}

impl Workspace {
    /// Starts or stops sidebar folder tree watching when the window activates or deactivates.
    /// On activation, also refreshes currently expanded local folders once to pick up any
    /// folders created or renamed while the window was inactive.
    pub(in crate::workspace) fn set_tree_watch_active(
        &mut self,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        self.tree_watch.active = active;
        if !active {
            self.tree_watch.watched.clear();
            self.tree_watch.pending_relist.clear();
            self.tree_watch.debounce_task = None;
            self.tree_watch.event_task = None;
            while self.tree_watch.rx.try_recv().is_ok() {}
            return;
        }
        self.sync_tree_watches(cx);
        let open_local: Vec<PathBuf> = self
            .sidebar
            .read(cx)
            .tree
            .open_dirs()
            .into_iter()
            .filter(|dir| is_local_candidate(dir))
            .take(MAX_TREE_WATCHES)
            .collect();
        for dir in open_local {
            self.list_tree_node(dir, false, cx);
        }
    }

    /// Synchronizes live directory watches with the set of currently expanded local folders.
    pub(in crate::workspace) fn sync_tree_watches(&mut self, cx: &mut Context<Self>) {
        if !self.tree_watch.active {
            return;
        }
        self.ensure_tree_watch_loop(cx);
        let desired: HashSet<PathBuf> = self
            .sidebar
            .read(cx)
            .tree
            .open_dirs()
            .into_iter()
            .filter(|dir| is_local_candidate(dir))
            .take(MAX_TREE_WATCHES)
            .collect();
        self.tree_watch
            .watched
            .retain(|dir, _| desired.contains(dir));
        let to_start: Vec<PathBuf> = desired
            .into_iter()
            .filter(|dir| !self.tree_watch.watched.contains_key(dir))
            .collect();
        for dir in to_start {
            let token = self.tree_watch.next_token;
            self.tree_watch.next_token = token.wrapping_add(1);
            self.tree_watch
                .watched
                .insert(dir.clone(), WatchEntry::Starting(token));
            let fs = Arc::clone(&self.services.fs);
            let shell = Arc::clone(&self.services.shell);
            let tx = self.tree_watch.tx.clone();
            let watch_dir = dir.clone();
            let opened = crate::ask::on_thread("tree-watch", move || {
                if !shell.is_local_disk(&watch_dir) {
                    return None;
                }
                let cb_dir = watch_dir.clone();
                fs.watch_changes(
                    &watch_dir,
                    Box::new(move |event| {
                        if let Some(msg) = classify_change_event(cb_dir.clone(), event) {
                            let _ = tx.send(msg);
                        }
                    }),
                )
                .ok()
            });
            cx.spawn(async move |this, cx| {
                let guard = opened.await.flatten();
                let _ = this.update(cx, |this, _| {
                    let still_wanted = this.tree_watch.active
                        && matches!(
                            this.tree_watch.watched.get(&dir),
                            Some(WatchEntry::Starting(t)) if *t == token
                        );
                    if !still_wanted {
                        drop(guard);
                        return;
                    }
                    match guard {
                        Some(guard) => {
                            this.tree_watch.watched.insert(dir, WatchEntry::Live(guard));
                        }
                        None => {
                            this.tree_watch.watched.remove(&dir);
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn ensure_tree_watch_loop(&mut self, cx: &mut Context<Self>) {
        if self.tree_watch.event_task.is_some() {
            return;
        }
        let rx = self.tree_watch.rx.clone();
        self.tree_watch.event_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv_async().await {
                let ok = this
                    .update(cx, |this, cx| {
                        this.handle_tree_watch_msg(msg, cx);
                    })
                    .is_ok();
                if !ok {
                    return;
                }
            }
        }));
    }

    fn handle_tree_watch_msg(&mut self, msg: TreeWatchMsg, cx: &mut Context<Self>) {
        if !self.tree_watch.active || !needs_relist(&self.sidebar.read(cx).tree, &msg) {
            return;
        }
        self.tree_watch.pending_relist.insert(msg.dir);
        if self.tree_watch.debounce_task.is_some() {
            return;
        }
        self.tree_watch.debounce_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RELIST_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.flush_tree_relists(cx);
            });
        }));
    }

    fn flush_tree_relists(&mut self, cx: &mut Context<Self>) {
        self.tree_watch.debounce_task = None;
        if !self.tree_watch.active {
            self.tree_watch.pending_relist.clear();
            return;
        }
        let dirs: Vec<PathBuf> = self.tree_watch.pending_relist.drain().collect();
        for dir in dirs {
            let still_open = {
                let tree = &self.sidebar.read(cx).tree;
                tree.is_open(&dir, false) || tree.is_open(&dir, true)
            };
            if still_open {
                self.list_tree_node(dir, false, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::{Entry, EntryKind};

    fn dir_entry(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    fn file_entry(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 128, None, 0)
    }

    #[test]
    fn classify_ignores_regular_file_presents_and_keeps_dir_and_removed() {
        let root = PathBuf::from(r"C:\work");
        let file_only = ChangeEvent::Changed(vec![Change::Present(
            root.join("frame_0001.png"),
            file_entry("frame_0001.png"),
        )]);
        assert_eq!(classify_change_event(root.clone(), file_only), None);

        let dir_added = ChangeEvent::Changed(vec![
            Change::Present(root.join("frame_0002.png"), file_entry("frame_0002.png")),
            Change::Present(root.join("new_folder"), dir_entry("new_folder")),
        ]);
        let msg = classify_change_event(root.clone(), dir_added).unwrap();
        assert!(msg.has_dir_present);
        assert!(msg.removed.is_empty());
        assert!(!msg.rescan);

        let removed = ChangeEvent::Changed(vec![Change::Removed(root.join("old_folder"))]);
        let msg = classify_change_event(root.clone(), removed).unwrap();
        assert!(!msg.has_dir_present);
        assert_eq!(msg.removed, vec![root.join("old_folder")]);

        let rescan = classify_change_event(root, ChangeEvent::Rescan).unwrap();
        assert!(rescan.rescan);
    }

    #[test]
    fn needs_relist_filters_collapsed_and_non_folder_removals() {
        let root = PathBuf::from(r"C:\work");
        let sub = root.join("sub");
        let mut tree = Tree::default();

        // Collapsed folder never triggers relist.
        let dir_msg = TreeWatchMsg {
            dir: root.clone(),
            has_dir_present: true,
            removed: Vec::new(),
            has_unknown: false,
            rescan: false,
        };
        assert!(!needs_relist(&tree, &dir_msg));

        // Expand `root` and populate `sub`.
        tree.open_for_test(&root, vec![sub.clone()]);
        assert!(needs_relist(&tree, &dir_msg));

        // Removing a file (not in `children`) does not trigger relist.
        let removed_file = TreeWatchMsg {
            dir: root.clone(),
            has_dir_present: false,
            removed: vec![root.join("temp.png")],
            has_unknown: false,
            rescan: false,
        };
        assert!(!needs_relist(&tree, &removed_file));

        // Removing a listed subfolder triggers relist.
        let removed_dir = TreeWatchMsg {
            dir: root,
            has_dir_present: false,
            removed: vec![sub],
            has_unknown: false,
            rescan: false,
        };
        assert!(needs_relist(&tree, &removed_dir));
    }
}
