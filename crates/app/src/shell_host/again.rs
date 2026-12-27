// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What each open menu was read from, so a command picked from a menu whose host is gone by then
//! (an extension crashed in it while the menu was open) can still run: the menu is read again in
//! the next host and the same item is run there (#949). Only for a command that never began.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::shell::{MenuHandler, ShellError, ShellMenu, ShellMenuEntry};

/// Where a menu came from.
#[derive(Clone, Debug)]
pub(super) enum Source {
    /// The whole Windows menu.
    Whole { background: bool, extended: bool },
    /// One extension's menu.
    Handler {
        background: bool,
        extended: bool,
        handler: MenuHandler,
        group: u64,
    },
    /// One drag-and-drop handler's menu, for a drop on `folder`.
    Drop {
        folder: PathBuf,
        handler: MenuHandler,
        group: u64,
    },
}

impl Source {
    /// The single extension it was read from; `None` for the whole menu.
    pub(super) const fn handler(&self) -> Option<&MenuHandler> {
        match self {
            Self::Whole { .. } => None,
            Self::Handler { handler, .. } | Self::Drop { handler, .. } => Some(handler),
        }
    }
}

/// A menu that was read and not released yet.
pub(super) struct Read {
    session: u64,
    /// Shared by the menus read for the same items.
    paths: Arc<[PathBuf]>,
    source: Source,
    /// Its items that can be run: id, and what the item says ([`runnable`]).
    items: Vec<(u32, u64)>,
}

/// The menus read last, oldest first.
static READ: Mutex<VecDeque<Read>> = Mutex::new(VecDeque::new());
/// Most menus kept. They are forgotten as they are released; this only bounds ones that never are.
const KEPT: usize = 64;

/// Keeps what `menu` was read from.
pub(super) fn note(paths: &[PathBuf], source: Source, menu: &ShellMenu) {
    let items = runnable(&menu.entries);
    let mut read = READ.lock();
    let paths = read
        .iter()
        .rev()
        .find(|r| *r.paths == *paths)
        .map_or_else(|| Arc::from(paths), |r| Arc::clone(&r.paths));
    if read.len() >= KEPT {
        read.pop_front();
    }
    read.push_back(Read {
        session: menu.session,
        paths,
        source,
        items,
    });
}

/// Menu `session` was released, or one of its items is being run: what it was read from.
pub(super) fn take(session: u64) -> Option<Read> {
    let mut read = READ.lock();
    let at = read.iter().position(|r| r.session == session)?;
    read.remove(at)
}

impl Read {
    /// Reads the menu again and finds `item` in it: the new menu's session and the item's id
    /// there. `None` when the menu can't be read or no longer has the item.
    pub(super) fn again(&self, item: u32) -> Option<(u64, u32)> {
        let menu = match self.read() {
            Ok(menu) => menu,
            Err(e) => {
                log::warn!("menu host: menu not read again: {e}");
                return None;
            }
        };
        let found = same_item(&self.items, item, &runnable(&menu.entries));
        if found.is_none() {
            super::release(menu.session);
        }
        found.map(|id| (menu.session, id))
    }

    fn read(&self) -> Result<ShellMenu, ShellError> {
        match &self.source {
            Source::Whole {
                background,
                extended,
            } => super::query(&self.paths, *background, *extended),
            Source::Handler {
                background,
                extended,
                handler,
                group,
            } => super::query_handler(&self.paths, *background, *extended, handler, *group)
                .map(|(menu, _)| menu),
            Source::Drop {
                folder,
                handler,
                group,
            } => super::query_drop_handler(&self.paths, Path::new(folder), handler, *group)
                .map(|(menu, _)| menu),
        }
    }
}

/// The items of a menu that can be run, its submenus' too: each one's id, and a hash of what it
/// says (its label, its verb and the submenus it is in).
fn runnable(entries: &[ShellMenuEntry]) -> Vec<(u32, u64)> {
    fn walk(entries: &[ShellMenuEntry], within: u64, items: &mut Vec<(u32, u64)>) {
        for entry in entries {
            match entry {
                ShellMenuEntry::Item {
                    id,
                    verb,
                    label,
                    enabled: true,
                    ..
                } => items.push((*id, hash(&(within, label, verb)))),
                ShellMenuEntry::Submenu {
                    label, children, ..
                } => walk(children, hash(&(within, label)), items),
                ShellMenuEntry::Item { .. } | ShellMenuEntry::Separator => {}
            }
        }
    }
    let mut items = Vec::new();
    walk(entries, 0, &mut items);
    items
}

fn hash(what: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    what.hash(&mut hasher);
    hasher.finish()
}

/// The id in menu `now` of the item that was `item` in menu `before`: the only one saying the
/// same in both. Where several do, only when the two menus are the same throughout; `None` when
/// it isn't certain, so another command is never run in its place.
fn same_item(before: &[(u32, u64)], item: u32, now: &[(u32, u64)]) -> Option<u32> {
    let says = before.iter().find(|(id, _)| *id == item)?.1;
    if before == now {
        return Some(item);
    }
    let only = |items: &[(u32, u64)]| {
        let mut alike = items.iter().filter(|(_, s)| *s == says);
        let first = alike.next()?.0;
        alike.next().is_none().then_some(first)
    };
    only(before).and_then(|_| only(now))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::time::{Duration, Instant};

    use super::super::{BEGUN_REPLY, HOST, HostReply, HostRequest, Reply};
    use super::*;

    /// In the folder of the item asked about: when the next host is to end ([`host_child`]).
    const CRASH: &str = "crash.txt";
    /// There too: the commands that ran, one a line.
    const RAN: &str = "ran.txt";

    /// Stands for the host process in tests: the test binary started by `spawn_host` runs only
    /// this. Its menus have "Commit" and "Delete", after an item of the extension that crashes
    /// while it is about to.
    #[test]
    #[ignore = "started by the menu host tests as their host process"]
    #[expect(
        clippy::print_stdout,
        reason = "ends the harness's line so replies start on their own"
    )]
    fn host_child() {
        if std::env::var_os("ARKE_SHELL_HOST_CHILD").is_none() {
            return;
        }
        println!();
        let say = |id: u64, reply: Reply| {
            let line = serde_json::to_string(&HostReply {
                id,
                result: Ok(reply),
            });
            let mut out = std::io::stdout();
            writeln!(out, "{}", line.unwrap()).unwrap();
            out.flush().unwrap();
        };
        let mut folder = PathBuf::new();
        let mut labels: Vec<&str> = Vec::new();
        for line in std::io::stdin().lines() {
            let Ok(request) = serde_json::from_str::<HostRequest>(&line.unwrap()) else {
                continue;
            };
            // Ends the process if it is to crash `when`, once.
            let crash = |folder: &Path, when: &str| {
                let file = folder.join(CRASH);
                if std::fs::read_to_string(&file).is_ok_and(|text| text == when) {
                    std::fs::remove_file(&file).unwrap();
                    std::process::exit(3);
                }
            };
            match request {
                HostRequest::Query { id, ref paths, .. }
                | HostRequest::QueryHandler { id, ref paths, .. } => {
                    folder = paths[0].parent().unwrap().to_path_buf();
                    crash(&folder, "reading");
                    labels = vec!["Commit", "Delete"];
                    if folder.join(CRASH).exists() {
                        labels.insert(0, "Cloud");
                    }
                    let entries = (1..)
                        .zip(&labels)
                        .map(|(id, label)| ShellMenuEntry::Item {
                            id,
                            verb: None,
                            label: (*label).to_owned(),
                            access: None,
                            enabled: true,
                            checked: false,
                            default: false,
                            icon: None,
                        })
                        .collect();
                    let menu = ShellMenu {
                        session: 1,
                        entries,
                        ..ShellMenu::default()
                    };
                    let reply = if matches!(request, HostRequest::Query { .. }) {
                        Reply::Menu {
                            menu,
                            timing: crate::platform::context_menu::ReadTiming::default(),
                        }
                    } else {
                        Reply::Part { menu, ms: 1 }
                    };
                    say(id, reply);
                    crash(&folder, "open");
                }
                HostRequest::Invoke { id, item, .. } => {
                    crash(&folder, "asked");
                    say(BEGUN_REPLY, Reply::Begun);
                    let mut ran = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(folder.join(RAN))
                        .unwrap();
                    writeln!(ran, "{}", labels[item as usize - 1]).unwrap();
                    crash(&folder, "running");
                    say(id, Reply::Invoked);
                }
                HostRequest::DriveVerb { id, .. } => say(id, Reply::DriveVerbRan),
                _ => {}
            }
        }
        std::process::exit(0);
    }

    /// #949: an extension crashes the host while the menu is open, or as the command is asked
    /// for. The command still runs, once, though its id has moved. One that had begun isn't run
    /// again.
    #[test]
    fn a_command_runs_though_its_host_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("repo")];
        let commit = |menu: &ShellMenu| {
            menu.entries.iter().find_map(|e| match e {
                ShellMenuEntry::Item { id, label, .. } if label == "Commit" => Some(*id),
                _ => None,
            })
        };
        // Reads a menu in a host that crashes `when`, picks "Commit" in it, and says whether that
        // worked and what ran.
        let pick = |when: &str, whole: bool| {
            std::fs::write(dir.path().join(CRASH), when).unwrap();
            let menu = if whole {
                super::super::query(&paths, false, false).unwrap()
            } else {
                super::super::query_handler(&paths, false, false, &MenuHandler::send_to(), 1)
                    .unwrap()
                    .0
            };
            let id = commit(&menu).unwrap();
            assert_eq!(id, 2, "after the item of the extension that crashes");
            if when == "open" {
                let deadline = Instant::now() + Duration::from_secs(20);
                while HOST.lock().as_mut().is_some_and(super::super::Host::alive) {
                    assert!(Instant::now() < deadline, "the host didn't end");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let result = super::super::invoke(menu.session, id, (0, 0), None);
            assert!(!dir.path().join(CRASH).exists(), "it crashed");
            let ran = std::fs::read_to_string(dir.path().join(RAN)).unwrap_or_default();
            let _ = std::fs::remove_file(dir.path().join(RAN));
            (result.is_ok(), ran)
        };
        for whole in [true, false] {
            assert_eq!(pick("open", whole), (true, "Commit\n".to_owned()));
            assert_eq!(pick("asked", whole), (true, "Commit\n".to_owned()));
            assert_eq!(pick("running", whole), (false, "Commit\n".to_owned()));
        }
        assert!(READ.lock().is_empty(), "nothing kept");

        // A host gone while it reads a menu after others it read well: read again in the next.
        let menu = super::super::query(&paths, false, false).unwrap();
        super::super::release(menu.session);
        std::fs::write(dir.path().join(CRASH), "reading").unwrap();
        let menu = super::super::query(&paths, false, false).unwrap();
        assert_eq!(commit(&menu), Some(1));
        // On its first menu it isn't: reading that menu is what crashes.
        std::fs::write(dir.path().join(CRASH), "reading").unwrap();
        super::super::invoke(menu.session, 1, (0, 0), None).unwrap();
        assert!(super::super::query(&paths, false, false).is_err());
    }

    /// What the hosts learned of this PC's menus doesn't go with the host that learned it: here one
    /// that ran a drive's verb, before there was a spare to take its place.
    #[test]
    fn what_was_learned_outlives_its_host() {
        let dir = tempfile::tempdir().unwrap();
        let menu = super::super::query(&[dir.path().join("notes.txt")], false, false).unwrap();
        super::super::release(menu.session);
        assert_eq!(super::super::learned_now().recent.len(), 1, "learned");
        let ran = super::super::run_drive_verb(dir.path(), "eject");
        assert!(matches!(ran, Some(Ok(()))), "{ran:?}");
        super::super::with_host(|_| Ok(())).unwrap();
        assert_eq!(super::super::learned_now().recent.len(), 1, "still known");
    }

    /// The same item is found by what it says, wherever its id went; never another one.
    #[test]
    fn an_item_is_found_again_by_what_it_says() {
        // Commit, Log, and two items that say the same.
        let before = [(1, 10), (2, 20), (3, 30), (4, 30)];
        assert_eq!(same_item(&before, 2, &before), Some(2));
        // An extension that crashed adds nothing this time: the ids move up.
        let moved = [(1, 20), (2, 30), (3, 30)];
        assert_eq!(same_item(&before, 2, &moved), Some(1));
        // Gone, though another item has its id now.
        assert_eq!(same_item(&before, 1, &moved), None);
        // Two alike: certain only in the very same menu.
        assert_eq!(same_item(&before, 3, &before), Some(3));
        assert_eq!(same_item(&before, 3, &moved), None);
        assert_eq!(same_item(&before, 4, &[(1, 30)]), None);
        // Not an item that was in the menu (a submenu filled later).
        assert_eq!(same_item(&before, 9, &before), None);
    }
}
