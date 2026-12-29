// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! [`Shell`] in a browser: one disk with the usual folders, a clipboard for its files, and the file
//! operations and Recycle Bin of [`files`]. There are no other programs, system menus or icons.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

use super::files;
use crate::shell::{
    ClipboardFiles, FileOp, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind, RecycledItem,
    SettledOp, Shell, ShellError, ShellMenu, Undo, WallClock, WindowRef, short_time_text,
};

/// Free and total bytes of the disk shown.
const SPACE: (u64, u64) = (318_000_000_000, 512_000_000_000);

/// The files on the clipboard and how often it changed.
static CLIPBOARD: Mutex<(Option<ClipboardFiles>, u32)> = Mutex::new((None, 1));

/// `time` on the page's clock: year, month, day, hour, minute, second.
fn local(time: SystemTime) -> Option<(i64, u32, u32, i64, i64, i64)> {
    let secs = i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?
        + crate::web::utc_offset::<i64>();
    let (year, month, day) = arke_core::time::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    Some((
        year.into(),
        u32::try_from(month).ok()?,
        u32::try_from(day).ok()?,
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
    ))
}

fn wall(time: SystemTime) -> Option<WallClock> {
    let (year, month, day, hour, minute, _) = local(time)?;
    Some(WallClock {
        year,
        month,
        day,
        hour: hour as u32,
        minute: minute as u32,
    })
}

/// What stands for the operating system's shell in a page.
#[derive(Default)]
pub(crate) struct SystemShell;

impl Shell for SystemShell {
    fn load_places(&self) -> Vec<Place> {
        let home = arke_platform::paths::home();
        let folders = [
            ("", "place.profile", KnownFolder::Profile),
            ("Desktop", "place.desktop", KnownFolder::Desktop),
            ("Downloads", "place.downloads", KnownFolder::Downloads),
            ("Documents", "place.documents", KnownFolder::Documents),
            ("Pictures", "place.pictures", KnownFolder::Pictures),
            ("Music", "place.music", KnownFolder::Music),
            ("Videos", "place.videos", KnownFolder::Videos),
        ];
        folders
            .into_iter()
            .map(|(name, label, known)| Place {
                label: t!(label).into_owned(),
                path: if name.is_empty() {
                    home.clone()
                } else {
                    home.join(name)
                },
                kind: PlaceKind::Folder(known),
            })
            .filter(|place| place.path.is_dir())
            .chain([Place {
                label: t!("drive.local").into_owned(),
                path: PathBuf::from("/"),
                kind: PlaceKind::Drive {
                    remote: false,
                    space: Some(SPACE),
                },
            }])
            .collect()
    }

    fn open(&self, _path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    /// Environment variables aren't expanded here: the text stays as written.
    fn expand_env(&self, input: &str) -> String {
        input.to_owned()
    }

    fn format_time(&self, time: SystemTime) -> String {
        wall(time).map_or_default(|t| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                t.year, t.month, t.day, t.hour, t.minute
            )
        })
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        let (Some(then), Some(now)) = (wall(time), wall(SystemTime::now())) else {
            return String::new();
        };
        short_time_text(then, now, |_| None)
    }

    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        let (year, month, day, hour, minute, second) = local(time)?;
        Some([
            year as u16,
            month as u16,
            day as u16,
            hour as u16,
            minute as u16,
            second as u16,
        ])
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        roots.iter().map(|root| (root.clone(), SPACE)).collect()
    }

    fn has_recycle_bin(&self, _path: &Path) -> bool {
        true
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<usize, ShellError> {
        found(files::bin());
        Ok(0)
    }

    fn recycle_bin_holds_any(&self) -> bool {
        !files::bin().is_empty()
    }

    fn recycle_restore(
        &self,
        items: &[RecycledItem],
        _owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        files::restore(items)
    }

    fn recycle_purge(
        &self,
        items: &[RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        files::purge(items, progress)
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        files::run(op, &Arc::default())
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        files::run(op, progress)
    }

    fn undo(&self, undo: &Undo, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        files::undo(undo, &Arc::default())
    }

    fn undo_tracked(
        &self,
        undo: &Undo,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        files::undo(undo, progress)
    }

    fn has_shell_menu(&self, _items: &[(PathBuf, bool)], _background: bool) -> bool {
        false
    }

    fn file_op(&self, op: &FileOp, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        files::run(op, &Arc::default()).0
    }

    fn file_op_settled(
        &self,
        op: &SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        files::run_settled(op, progress)
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        let mut clipboard = CLIPBOARD.lock();
        *clipboard = (Some(files.clone()), clipboard.1 + 1);
        Ok(clipboard.1)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        let clipboard = CLIPBOARD.lock();
        Ok(clipboard.0.clone().map(|files| (files, clipboard.1)))
    }

    fn clear_clipboard_if(&self, seq: u32) {
        let mut clipboard = CLIPBOARD.lock();
        if clipboard.1 == seq {
            *clipboard = (None, seq + 1);
        }
    }

    fn clipboard_seq(&self) -> u32 {
        CLIPBOARD.lock().1
    }

    fn clipboard_has_files(&self) -> bool {
        CLIPBOARD.lock().0.is_some()
    }

    fn is_local_disk(&self, _path: &Path) -> bool {
        true
    }

    fn is_fixed_disk(&self, _path: &Path) -> bool {
        true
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
        let mut clipboard = CLIPBOARD.lock();
        *clipboard = (None, clipboard.1 + 1);
        Ok(())
    }

    fn reveal_in_explorer(&self, _path: &Path, _select: bool) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    /// No ANSI code page here: the bytes are read as UTF-8.
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}
