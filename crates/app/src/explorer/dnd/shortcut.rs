// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where the shortcuts a drag comes over lead (#1786): a shortcut to a folder takes drops as that
//! folder does (the drop policy's "Shortcuts").
//!
//! A shortcut is read only once a drag is over it, on a thread of its own, and what was found is
//! kept until the drag is over ([`find`], [`known`], [`forget`]). A drop that comes before the
//! answer reads it for itself ([`read`]): the drag's own answers end with the drag.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Fs;
use gpui::{App, Window};

use crate::explorer::{Services, spawn_thread};
use crate::shell::Shell;

/// Where a shortcut leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Lead {
    /// To this folder.
    Folder(PathBuf),
    /// To a file, there or not, or to something that isn't on the disk: the shortcut opens what is
    /// dropped.
    Elsewhere,
    /// To a folder that is gone.
    Gone,
}

/// The shortcuts the drag in progress came over.
#[derive(Default)]
struct Leads {
    asked: HashMap<PathBuf, Asked>,
    /// The number given to the last one asked about.
    last: u64,
}

/// A shortcut being read, or read.
struct Asked {
    /// Tells it from the same shortcut asked about in an earlier drag, whose answer may still come.
    id: u64,
    lead: Option<Lead>,
}

// Not observed: read by the drag card and the place under the pointer while a drag is active; an
// answer refreshes the window itself ([`find`]).
impl gpui::Global for Leads {}

/// Whether the file at `path` is a Windows shortcut, by its name.
pub(super) fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// Whether where the file at `path` leads can be found out: it is a shortcut, and not one on a
/// server, on a phone or in an archive, which the system can't read there.
pub(super) fn is_readable(path: &Path) -> bool {
    is_shortcut(path) && !arke_core::site::off_disk(path)
}

/// Where the shortcut at `link` leads, as far as this drag has found out.
pub(super) fn known<'a>(link: &Path, cx: &'a App) -> Option<&'a Lead> {
    cx.try_global::<Leads>()?.asked.get(link)?.lead.as_ref()
}

/// The drag is over: the next one reads the shortcuts again.
pub(crate) fn forget(cx: &mut App) {
    if cx
        .try_global::<Leads>()
        .is_some_and(|leads| !leads.asked.is_empty())
    {
        cx.global_mut::<Leads>().asked.clear();
    }
}

/// A drag is over the shortcut at `link`: finds out where it leads, once per drag. `answered` runs
/// for each answer, which [`known`] tells from then on.
pub(super) fn find(
    link: &Rc<Path>,
    services: &Services,
    window: &Window,
    cx: &mut App,
    answered: impl Fn(&mut Window, &mut App) + 'static,
) {
    let leads = cx.default_global::<Leads>();
    if leads.asked.contains_key(&**link) {
        return;
    }
    leads.last += 1;
    let id = leads.last;
    leads
        .asked
        .insert(link.to_path_buf(), Asked { id, lead: None });
    let answers = read(link, services);
    let link = Rc::clone(link);
    window
        .spawn(cx, async move |cx| {
            while let Ok(lead) = answers.recv_async().await {
                let wanted = cx
                    .update(|window, cx| {
                        let wanted = note(&link, id, lead, cx);
                        if wanted {
                            answered(window, cx);
                        }
                        wanted
                    })
                    .unwrap_or(false);
                if !wanted {
                    break;
                }
            }
        })
        .detach();
}

/// Keeps an answer, if the drag that asked is still going.
fn note(link: &Path, id: u64, lead: Lead, cx: &mut App) -> bool {
    let asked = cx.default_global::<Leads>().asked.get_mut(link);
    match asked.filter(|asked| asked.id == id) {
        Some(asked) => {
            asked.lead = Some(lead);
            true
        }
        None => false,
    }
}

/// Reads the shortcut at `link` on a thread of its own. The first answer is good to act on;
/// another follows if a closer look changes it.
pub(super) fn read(link: &Path, services: &Services) -> flume::Receiver<Lead> {
    let (tx, rx) = flume::unbounded();
    let (shell, fs) = (Arc::clone(&services.shell), Arc::clone(&services.fs));
    let link = link.to_path_buf();
    spawn_thread("shortcut-drop", move || {
        find_out(&*shell, &*fs, &link, |lead| {
            // Nobody waits for it any more: the drag is over.
            let _ = tx.send(lead);
        });
    });
    rx
}

/// Tells `tell` where the shortcut at `link` leads. A shortcut records whether its target is a
/// folder. That counts at once where a look at the target could take long (a server that doesn't
/// answer, a disk that has to spin up): a folder is looked at all the same, which may put it right,
/// and a file isn't touched. On a fixed disk the look comes first. A target that is gone is
/// [`Lead::Gone`] only if it was a folder: the system finds a file that moved, or says it can't.
/// Background thread.
fn find_out(shell: &dyn Shell, fs: &dyn Fs, link: &Path, tell: impl Fn(Lead)) {
    let Some((target, recorded)) = shell.shortcut_record(link) else {
        tell(Lead::Elsewhere);
        return;
    };
    let says_folder = recorded.unwrap_or_else(|| ends_like_folder(&target));
    let fixed = shell.is_fixed_disk(&target);
    let is_root = fixed && target.parent().is_none();
    // A server is no folder on a disk, and a fixed disk's root is there with it.
    if is_root || arke_core::net::share_server(&target).is_some() {
        tell(Lead::Folder(target));
        return;
    }
    if !fixed {
        if !says_folder {
            tell(Lead::Elsewhere);
            return;
        }
        tell(Lead::Folder(target.clone()));
    }
    tell(match fs.stat(&target) {
        Ok(entry) if entry.is_dir_like() => Lead::Folder(as_listed(fs, &target)),
        Ok(_) => Lead::Elsewhere,
        Err(_) if !says_folder => Lead::Elsewhere,
        Err(error) if error.kind() == ErrorKind::NotFound => Lead::Gone,
        // It can't be looked at (no access, the server is away): the shortcut's word counts.
        Err(_) => Lead::Folder(target),
    });
}

/// Whether `path`, of which the shortcut recorded nothing else, reads like a folder's: with a
/// separator at its end, or no extension.
fn ends_like_folder(path: &Path) -> bool {
    path.extension().is_none() || path.to_string_lossy().ends_with(std::path::is_separator)
}

/// `path` as the folders above it list it. A shortcut keeps the spelling its target had when it
/// was made, and the dragged paths, which it is compared with (is it the folder they are in, or
/// one of them?), are spelled as the lists have them. Background thread.
fn as_listed(fs: &dyn Fs, path: &Path) -> PathBuf {
    let mut names = Vec::new();
    let mut at = path;
    while let (Some(parent), Some(name)) = (at.parent(), at.file_name()) {
        names.push(
            fs.listed_name(at)
                .map_or_else(|| name.to_owned(), OsString::from),
        );
        at = parent;
    }
    let mut listed = at.to_path_buf();
    listed.extend(names.iter().rev());
    listed
}
