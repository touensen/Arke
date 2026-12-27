// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! [`Shell`] where Arke isn't ported: no places, system menus, icons or clipboard, and every
//! action the user asks for fails as unsupported. What the trait answers by default (most of
//! it: nothing found, or unsupported) stays as it is.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::shell::{
    ClipboardFiles, FileOp, OpOutcome, OpProgress, Place, SettledOp, Shell, ShellError, ShellMenu,
    Undo, WindowRef,
};

/// The operating system's shell, where Arke has none yet.
#[derive(Default)]
pub(crate) struct SystemShell;

impl Shell for SystemShell {
    fn load_places(&self) -> Vec<Place> {
        Vec::new()
    }

    fn open(&self, _path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    /// Environment variables aren't expanded here: the text stays as written.
    fn expand_env(&self, input: &str) -> String {
        input.to_owned()
    }

    fn format_time(&self, time: SystemTime) -> String {
        utc_text(time)
    }

    fn file_op(&self, _op: &FileOp, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn file_op_settled(
        &self,
        _op: &SettledOp,
        _owner: Option<WindowRef>,
        _progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        (Err(ShellError::Unsupported), None)
    }

    fn set_clipboard_files(&self, _files: &ClipboardFiles) -> Result<u32, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        Ok(None)
    }

    fn clear_clipboard_if(&self, _seq: u32) {}

    fn clipboard_seq(&self) -> u32 {
        0
    }

    fn clipboard_has_files(&self) -> bool {
        false
    }

    /// Not told here, so no path counts as a local disk (the cautious answer).
    fn is_local_disk(&self, _path: &Path) -> bool {
        false
    }

    /// Not told here, so no path counts as a fixed disk (the cautious answer).
    fn is_fixed_disk(&self, _path: &Path) -> bool {
        false
    }

    fn file_icon(&self, _path: &Path, _size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    fn shell_menu(
        &self,
        _paths: &[PathBuf],
        _background: bool,
        _extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn invoke_shell_menu(
        &self,
        _session: u64,
        _id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn release_shell_menu(&self, _session: u64) {}

    fn set_clipboard_text(&self, _text: &str) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn reveal_in_explorer(&self, _path: &Path, _select: bool) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    /// No ANSI code page here: the bytes are read as UTF-8.
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// `time` as `YYYY-MM-DD HH:MM` in UTC (the local time zone isn't read here, as in
/// `sys::clock`); empty before 1970.
fn utc_text(time: SystemTime) -> String {
    let Some(secs) = time
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
    else {
        return String::new();
    };
    let (year, month, day) = arke_core::time::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        of_day / 3600,
        of_day % 3600 / 60
    )
}
