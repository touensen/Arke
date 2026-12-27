// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a platform call failed with: [`PlatformError`], and the reasons network shares
//! ([`NetError`]) and drives ([`EjectError`]) give.
//!
//! These carry what happened, not what to tell the user: the app turns them into its
//! `ShellError` (`shell.rs`), whose Display is the localized text Arke shows. The Display here is
//! plain English, for logs and test failures.

use std::path::PathBuf;

use crate::types::{ItemFailure, OsError};

/// Why a platform call failed.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// A system call failed; the system's text for it.
    #[error("{0}")]
    Os(#[from] OsError),
    /// A file system or process call failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// A path could not be turned into a shell item.
    #[error("{}: {source}", .path.display())]
    Path {
        /// The path that failed.
        path: PathBuf,
        /// Why the shell rejected it.
        #[source]
        source: OsError,
    },
    /// Not available here.
    #[error("not supported")]
    Unsupported,
    /// Some items of a file operation failed while the rest completed.
    #[error("{} failed: {}", items(.failed.len()), list(.failed))]
    Items {
        /// The items that failed, in order.
        failed: Vec<ItemFailure>,
    },
    /// Cancelled partway, after items had already failed or while one was half deleted.
    #[error("stopped before the end{}", stopped(.partial.as_deref(), .failed))]
    Stopped {
        /// The item being deleted when it stopped, if part of it was already gone.
        partial: Option<String>,
        /// Items that failed before it stopped, in order.
        failed: Vec<ItemFailure>,
    },
    /// A Recycle Bin item to put back or purge is no longer where it was recorded.
    #[error("{name} is no longer there")]
    Missing {
        /// The item's name (or recorded location).
        name: String,
    },
    /// Another program holds the clipboard.
    #[error("the clipboard is being used by another program")]
    ClipboardBusy,
    /// There are no files to put on (or read from) the clipboard.
    #[error("there are no files on the clipboard")]
    ClipboardEmpty,
    /// Clipboard memory could not be locked.
    #[error("the clipboard memory could not be locked")]
    ClipboardLock,
    /// Global memory for clipboard or drag data was not available.
    #[error("HGLOBAL")]
    GlobalMemory,
    /// The thread that reads context menus could not start.
    #[error("the menu thread could not start")]
    MenuThreadStart,
    /// The context menu thread has exited.
    #[error("the menu thread is gone")]
    MenuThreadGone,
    /// The context menu thread did not reply.
    #[error("the menu thread did not reply")]
    MenuThreadNoReply,
    /// The menu session was replaced or released before an item was invoked.
    #[error("the menu has expired")]
    MenuExpired,
    /// A helper process exited without answering.
    #[error("the helper process is gone")]
    HostGone,
    /// Error text a helper process reported.
    #[error("{0}")]
    Host(String),
    /// A request to a helper process could not be encoded.
    #[error("{0}")]
    Encode(#[source] serde_json::Error),
    /// The program files were dropped or copied from handed none of them over.
    #[error("the program the files came from didn't hand them over")]
    VirtualNone,
    /// The program a dropped or copied file came from stopped before the end of it.
    #[error("only {got} of {size} bytes came")]
    VirtualShort {
        /// How many bytes came.
        got: u64,
        /// How many it said there were.
        size: u64,
    },
    /// A drop the folder's shell drop target turned down (`windows/shell_drop.rs`).
    #[error("this folder doesn't take what was dropped")]
    DropRefused,
    /// A dropped or copied file could not be had from the program it came from.
    #[error("couldn't get {name} from the program it came from: {error}")]
    VirtualFailed {
        /// Its relative name in the drop.
        name: String,
        /// Why.
        error: Box<Self>,
    },
}

#[cfg(windows)]
impl From<windows::core::Error> for PlatformError {
    fn from(e: windows::core::Error) -> Self {
        Self::Os(e.into())
    }
}

/// "1 item", "3 items".
fn items(n: usize) -> String {
    if n == 1 {
        "1 item".to_owned()
    } else {
        format!("{n} items")
    }
}

/// Each failure's name, reason, the system's text and the programs holding it.
fn list(failed: &[ItemFailure]) -> String {
    failed
        .iter()
        .map(|f| {
            let detail = (!f.detail.is_empty()).then(|| format!(" ({})", f.detail));
            let holders = f
                .holders
                .iter()
                .map(|h| format!(", open in {} (PID {})", h.app, h.pid));
            std::iter::once(format!("{}: {:?}", f.name(), f.reason))
                .chain(detail)
                .chain(holders)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What follows "stopped before the end": the item partly deleted, and what failed.
fn stopped(partial: Option<&str>, failed: &[ItemFailure]) -> String {
    let partial = partial.map(|name| format!("; {name} was only partly deleted"));
    let failed =
        (!failed.is_empty()).then(|| format!("; {} failed: {}", items(failed.len()), list(failed)));
    partial.into_iter().chain(failed).collect()
}

/// Why connecting to, disconnecting or mapping a network share failed.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// Access denied, wrong password, logon failure or unknown user name.
    #[error("the user name or password is wrong")]
    BadLogin,
    /// Already connected to this server with different credentials.
    #[error("already connected to this server with another account")]
    Conflict,
    /// The network path or share name was not found.
    #[error("the shared folder can't be found")]
    NotFound,
    /// The drive letter is already in use.
    #[error("the drive letter is already in use")]
    LetterUsed,
    /// Any other networking error; the system's text.
    #[error("{}", .0.message())]
    Os(#[source] OsError),
}

/// Why a drive could not be ejected.
#[derive(Debug, thiserror::Error)]
pub enum EjectError {
    /// The path is not a drive root.
    #[error("only drives can be ejected")]
    NotDrive,
    /// The drive's device could not be found.
    #[error("couldn't find the device for this drive")]
    NotFound,
    /// The system refused because the drive is in use, without naming who holds it.
    #[error("it's in use")]
    Busy,
    /// The system refused; `name` is the program or device it named as holding the drive.
    #[error("{name} is using it")]
    BusyBy {
        /// What the system reported as holding the drive.
        name: String,
    },
    /// The shell's own eject verb failed; the reason it gave.
    #[error("{0}")]
    Shell(String),
    /// The shell's eject verb started but the drive is still there: what it asked (the
    /// administrator prompt for a mounted VHD) was cancelled or not answered. Nothing to say.
    #[error("the drive is still there")]
    StillThere,
}
