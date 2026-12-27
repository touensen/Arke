// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The background service on Linux: what changed on the local disks, kept from boot on, so Arke's
//! whole-computer index takes in changes made while Arke was closed, as with Windows' USN journal.
//!
//! Linux file systems keep no such journal, so the service keeps one ([`changelog`]): it follows
//! each disk Arke indexes as a whole with fanotify ([`fan`]): one mark for the file system,
//! however many folders it has (inotify, which Arke uses without the service, needs one per
//! folder and runs out). btrfs refuses that mark on a subvolume, which is how Fedora, openSUSE and
//! others lay out `/` and `/home`; the service then mounts the file system's top level in its own
//! mount namespace and marks that, which covers every subvolume ([`mounts`]).
//!
//! - Started by systemd at boot (`arke-indexd.service`, [`install`]), as root, with only the
//!   capabilities it uses: `CAP_SYS_ADMIN` for fanotify and the btrfs mount,
//!   `CAP_DAC_READ_SEARCH` to turn fanotify's folder handles into paths, `CAP_SETUID` and
//!   `CAP_SETGID` to check paths as the connected user ([`privacy`]).
//! - Never reads a file's contents; its journal holds paths.
//! - Each disk's journal is saved under `/var/lib/arke-indexd` and taken up again after a clean
//!   stop. After a crash, or a disk changed while the service wasn't following it, its journal
//!   starts anew under a new ID, and Arke rebuilds that disk's index ([`changelog`]).
//! - Arke connects over `/run/arke-indexd/socket` ([`server`]). Only the users who installed or
//!   were added get an answer, and each only paths they could list themselves: root sees every
//!   user's files, the journal holds them all.

pub mod cli;
pub mod client;

mod changelog;
mod fan;
mod install;
mod mounts;
mod privacy;
mod server;
mod service;

/// Where the service keeps its journals, the disks to follow and the users it answers
/// (systemd's `StateDirectory`).
pub(crate) const STATE_DIR: &str = "/var/lib/arke-indexd";
/// Where the socket and the service's own mounts are (systemd's `RuntimeDirectory`).
pub(crate) const RUNTIME_DIR: &str = "/run/arke-indexd";
