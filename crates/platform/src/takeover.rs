// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Open folders in Arke": what the system's file manager would have shown, handed to Arke
//! (Windows: `windows/takeover.rs` and the app's folder handler).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use arke_core::takeover::Target;

/// A folder to show in Arke.
pub struct OpenRequest {
    /// The folder, the Recycle Bin or Home.
    pub target: Target,
    /// File names to select (items directly in the folder).
    pub select: Vec<String>,
    /// Thread of the Explorer window being replaced; it owns the foreground until it goes.
    pub explorer_thread: u32,
    /// From the early path (#285): File Explorer's launcher was ended, no window to replace. The
    /// tab it opens is marked, and a File Explorer window on the same target that comes anyway
    /// (the launcher had handed it over already) shows in that tab while it still shows it.
    pub early: bool,
    /// On the network from the early path, or on a drive only File Explorer sees: nobody looked
    /// whether the folder is there. Arke checks
    /// it off the UI thread first, answers `false` when it is not a folder it can list (File
    /// Explorer then gets it back), and opens nothing once `reply` is no longer awaited (no answer
    /// in time: File Explorer has it already).
    pub unchecked: bool,
    /// Answered `true` once Arke has a window for it; Explorer's window is closed only then.
    pub reply: flume::Sender<bool>,
    /// Set once the watcher stopped waiting for the answer and showed File Explorer's window
    /// again: File Explorer shows the folder, so Arke opens nothing, or it would show twice and
    /// File Explorer's window would stay once Arke's closes (#1336). Never set on the early path,
    /// whose launcher was ended: Arke is the only one left to show its folder, however late.
    pub explorer_kept: Arc<AtomicBool>,
}
