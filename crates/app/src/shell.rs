// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Abstraction over the OS shell. The real implementation is in `platform/windows.rs`; tests use a fake.
//!
//! Methods that block or run third-party code (`load_places`, `open`) must be called off the UI thread.
//! Pure methods (`expand_env`, `format_time`) are fine on the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use arke_core::failure::FailReason;

pub(crate) use crate::platform::menu_handler;
pub(crate) use menu_handler::{
    COMMAND_OWNER, HandlerKind, MenuHandler, SEND_TO, VERB_OWNER, item_kind_known, kind_matches,
};

// What platform calls fail with (`platform/error.rs`); [`ShellError`] has the text for it.
pub(crate) use crate::platform::error::{EjectError, NetError, PlatformError};

// What a drive's disc is (`platform/disc.rs`).
pub(crate) use crate::platform::disc::DiscMedia;

// Where a tagged item went (`platform/tag_mark.rs`, #312), and what is kept with it.
pub(crate) use crate::platform::tag_mark::Whereabouts;
pub(crate) use arke_core::tags::{FileId, Mark};

// The file types under "New" (`platform/shell_new.rs`, #735).
pub(crate) use crate::platform::shell_new::{NewFill, NewType, NewTypes};

// The data the platform layer works with (`platform/types.rs`).
/// "Open with" apps, from the shell host (Windows only).
#[cfg(windows)]
pub(crate) use crate::platform::types::AssocApp;
#[cfg(test)]
pub(crate) use crate::platform::types::Holder;
pub(crate) use crate::platform::types::{
    Access, BinAnswer, BinQuestion, ClipboardData, ClipboardFiles, CloudScan, CloudThumb,
    DragImage, DragImageRequest, DragOffers, FileDetails, FileOp, FolderVisit, Found, ItemFailure,
    Landing, NetConnect, OpOutcome, OpProgress, OsError, PdfRender, PickRequest, Placed,
    ProgramVersion, PutBack, RecycleIds, RecycledItem, Seen, SettledOp, ShellMenu, ShellMenuEntry,
    TypeApp, Undo, VolumeInfo, WindowRef, tidy_separators,
};

/// The system window GPUI draws `window` in, where the platform has one.
/// A moment on the local wall clock, as each system's [`Shell::format_time_short`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WallClock {
    pub(crate) year: i64,
    pub(crate) month: u32,
    pub(crate) day: u32,
    pub(crate) hour: u32,
    pub(crate) minute: u32,
}

/// The part of a moment [`short_time_text`] asks the system to spell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegionalPart {
    /// The time of day.
    Time,
    /// The full date.
    Date,
    /// The date without its year.
    MonthDay,
}

/// [`Shell::format_time_short`] for `then`, seen at `now`: the time only today and yesterday, the
/// month and day this year, the full date before. `regional` gives the system's own spelling of
/// a part of `then` where it has one (Windows' regional format, #467); without, 24-hour time and
/// Arke's dates.
pub(crate) fn short_time_text(
    then: WallClock,
    now: WallClock,
    regional: impl FnOnce(RegionalPart) -> Option<String>,
) -> String {
    let day_number = |t: WallClock| {
        arke_core::time::days_from_civil(t.year, i64::from(t.month), i64::from(t.day))
    };
    let (m, d) = (then.month.to_string(), then.day.to_string());
    let days = day_number(now) - day_number(then);
    if days != 0 && days != 1 && then.year == now.year {
        let own = t!("time.this_year", month = m, day = d).into_owned();
        // Words say which number is the month. Numbers alone go in the region's order, as the
        // full dates above and below them do: the language of the interface may have the other
        // one (#1494).
        if own.contains(char::is_alphabetic) {
            return own;
        }
        let Some(text) = regional(RegionalPart::MonthDay) else {
            return own;
        };
        // "04.12." but "04.12" in the languages that end it without the dot.
        return if own.contains('.') && !own.ends_with('.') {
            text.trim_end_matches('.').to_owned()
        } else {
            text
        };
    }
    match days {
        0 | 1 => {
            let clock = regional(RegionalPart::Time)
                .unwrap_or_else(|| format!("{:02}:{:02}", then.hour, then.minute));
            if days == 0 {
                t!("time.today", time = clock).into_owned()
            } else {
                t!("time.yesterday", time = clock).into_owned()
            }
        }
        _ => regional(RegionalPart::Date)
            .unwrap_or_else(|| t!("time.date", year = then.year, month = m, day = d).into_owned()),
    }
}

/// The month and day of a Windows short date pattern, without the year: `dd.MM.` of `dd.MM.yyyy`,
/// `MM-dd` of `yyyy-MM-dd`. `None` when the pattern has no day or month number or name, or has
/// the year between them.
#[cfg(any(windows, test))]
pub(crate) fn month_day_pattern(pattern: &str) -> Option<&str> {
    let (mut day, mut month, mut years) = (None, None, Vec::new());
    let mut quoted = false;
    let mut chars = pattern.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c == '\'' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some((at, next)) = chars.next_if(|&(_, next)| next == c) {
            end = at + next.len_utf8();
        }
        match c {
            // Three or more are the weekday.
            'd' if end - start <= 2 => day = Some(start..end),
            'M' => month = Some(start..end),
            'y' | 'g' => years.push(start),
            _ => {}
        }
    }
    let (day, month) = (day?, month?);
    let (start, mut end) = (day.start.min(month.start), day.end.max(month.end));
    if years.iter().any(|year| (start..end).contains(year)) {
        return None;
    }
    if pattern[end..].starts_with('.') {
        end += 1;
    }
    Some(&pattern[start..end])
}

#[cfg(test)]
mod short_time_tests {
    use super::*;

    const fn at(year: i64, month: u32, day: u32) -> WallClock {
        WallClock {
            year,
            month,
            day,
            hour: 9,
            minute: 5,
        }
    }

    #[test]
    fn a_short_date_pattern_loses_its_year() {
        for (pattern, want) in [
            ("dd.MM.yyyy", Some("dd.MM.")),
            ("d. M. yyyy", Some("d. M.")),
            ("M/d/yyyy", Some("M/d")),
            ("dd/MM/yyyy", Some("dd/MM")),
            ("yyyy-MM-dd", Some("MM-dd")),
            ("yyyy. MM. dd.", Some("MM. dd.")),
            ("ddd dd-MMM-yy", Some("dd-MMM")),
            ("d 'de' MMMM 'de' yyyy", Some("d 'de' MMMM")),
            ("dd/yyyy/MM", None),
            ("MM/yyyy", None),
            ("", None),
        ] {
            assert_eq!(month_day_pattern(pattern), want, "{pattern}");
        }
    }

    /// Dates of this year are in the region's order, as those of other years are: an English
    /// interface in the Czech Republic had 12/4 among dates like 09.05.2024 (#1494).
    #[test]
    fn this_years_dates_follow_the_region() {
        let now = at(2026, 12, 13);
        let czech = |part| {
            Some(
                match part {
                    RegionalPart::Time => "9:05",
                    RegionalPart::Date => "09.05.2024",
                    RegionalPart::MonthDay => "04.12.",
                }
                .to_owned(),
            )
        };
        rust_i18n::set_locale("en");
        assert_eq!(short_time_text(at(2026, 12, 4), now, czech), "04.12.");
        assert_eq!(short_time_text(at(2024, 5, 9), now, czech), "09.05.2024");
        assert_eq!(short_time_text(now, now, czech), "Today 9:05");
        assert_eq!(short_time_text(at(2026, 12, 4), now, |_| None), "12/4");
        // Russian ends it without the dot; Chinese names the month and the day.
        rust_i18n::set_locale("ru");
        assert_eq!(short_time_text(at(2026, 12, 4), now, czech), "04.12");
        rust_i18n::set_locale("zh-TW");
        assert_eq!(short_time_text(at(2026, 12, 4), now, czech), "12 月 4 日");
        rust_i18n::set_locale("en");
    }
}

/// The system's handle of `window`: its HWND on Windows, its X11 window id under X11. None under
/// Wayland, which has no handle a client could place, restore or order a window by.
pub(crate) fn window_ref(window: &gpui::Window) -> Option<WindowRef> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(WindowRef::from_raw(h.hwnd.get())),
        RawWindowHandle::Xcb(h) => isize::try_from(h.window.get())
            .ok()
            .map(WindowRef::from_raw),
        RawWindowHandle::Xlib(h) => isize::try_from(h.window).ok().map(WindowRef::from_raw),
        _ => None,
    }
}

/// `paths` split into the groups that are opened by one call (#747): files with the same `key`
/// (what decides the program they open with: the file type's handler), wherever they are, as
/// File Explorer hands search results from many folders to one program (#1979). A caller whose
/// programs can't take files from several folders at once puts the folder in the key. A file
/// with no key opens alone. Groups, and the files in them, keep the order of `paths`. Pure.
pub(crate) fn open_groups<K: Eq>(
    paths: &[PathBuf],
    mut key: impl FnMut(&Path) -> Option<K>,
) -> Vec<Vec<PathBuf>> {
    let mut groups: Vec<(Option<K>, Vec<PathBuf>)> = Vec::new();
    for path in paths {
        match key(path) {
            Some(program) => {
                if let Some((_, files)) = groups
                    .iter_mut()
                    .find(|(group, _)| group.as_ref() == Some(&program))
                {
                    files.push(path.clone());
                } else {
                    groups.push((Some(program), vec![path.clone()]));
                }
            }
            None => groups.push((None, vec![path.clone()])),
        }
    }
    groups.into_iter().map(|(_, files)| files).collect()
}

/// Whether opening `path` runs it (a program, a script, an installer, a shortcut) rather than
/// handing it to a viewer: these are never opened together with others (#747), each starts on its
/// own as before. By extension, case-insensitive; no extension counts too. Pure.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "files open together only through Windows' shell")
)]
pub(crate) fn runs_itself(path: &Path) -> bool {
    path.extension().is_none_or(|ext| {
        [
            "exe",
            "com",
            "bat",
            "cmd",
            "msi",
            "msix",
            "appx",
            "scr",
            "ps1",
            "vbs",
            "js",
            "wsf",
            "lnk",
            "url",
            "cpl",
            "msc",
            "jar",
            "reg",
            "inf",
            "appref-ms",
        ]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// The localized reason a share could not be connected, disconnected or mapped, for Arke's dialog
/// and notices.
pub(crate) fn net_error_text(error: &NetError) -> String {
    match error {
        NetError::BadLogin => t!("net.bad_login").into_owned(),
        NetError::Conflict => t!("net.conflict").into_owned(),
        NetError::NotFound => t!("net.not_found").into_owned(),
        NetError::LetterUsed => t!("net.letter_used").into_owned(),
        NetError::Os(e) => e.message().to_owned(),
    }
}

/// The localized reason a drive could not be ejected, for the notice.
pub(crate) fn eject_error_text(error: &EjectError) -> String {
    match error {
        EjectError::NotDrive => t!("eject.not_drive").into_owned(),
        EjectError::NotFound => t!("eject.not_found").into_owned(),
        EjectError::Busy => t!("eject.busy").into_owned(),
        EjectError::BusyBy { name } => t!("eject.busy_by", name = name).into_owned(),
        EjectError::Shell(reason) => reason.clone(),
        // Not shown: the sidebar says nothing for it (`eject_drive_by`).
        EjectError::StillThere => String::new(),
    }
}

/// Errors from [`Shell`] and its platform implementations (`win*.rs`). Display is the localized,
/// user-facing text; callers put it in notices and banners as is.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(
    not(windows),
    expect(
        dead_code,
        reason = "some failures only Windows' shell and shell host report"
    )
)]
pub(crate) enum ShellError {
    /// A system call failed; shows the system's text for it.
    #[error("{0}")]
    Os(#[from] OsError),
    /// A file system or process call failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// A path could not be turned into a shell item.
    #[error("{}", t!("error.path", path = .path.display(), error = .source))]
    Path {
        /// The path that failed.
        path: PathBuf,
        /// Why the shell rejected it.
        #[source]
        source: OsError,
    },
    /// Launching was denied, usually by antivirus or policy blocking other programs.
    #[error("{}", t!("error.open_blocked", error = .0.message()))]
    OpenBlocked(#[source] OsError),
    /// The file's type opens with Arke itself, so opening it would only come back here (#913).
    #[error("{}", t!("error.opens_with_arke"))]
    OpensWithArke,
    /// A remote server sent the file on to another server (`https://host:port`) the user hasn't
    /// allowed for the location: they are asked (#381, #1404).
    #[error("{}", arke_remote::RemoteError::Elsewhere(.0.clone()))]
    Elsewhere(String),
    /// Not available on this shell (default trait implementations). The text names no command: it
    /// is shown for whichever one hit it (Undo, Choose another app, ...).
    #[error("{}", t!("error.unsupported"))]
    Unsupported,
    /// The system has no way to ask for administrator permission (Linux: no `pkexec`, or no
    /// polkit agent to show its prompt), so nothing ran as administrator.
    #[error("{}", t!("elevate.no_prompt"))]
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "Windows always has its elevation prompt")
    )]
    NoAdminPrompt,
    /// A required environment variable (named) is not set.
    #[error("{0}")]
    MissingEnv(&'static str),
    /// Some items of a file operation failed while the rest completed. Each failure names its item
    /// and why, in words the user can act on ("open in Word (PID 1234)").
    #[error("{}", items_failed(.failed))]
    Items {
        /// The items that failed, in order.
        failed: Vec<ItemFailure>,
    },
    /// Cancelled partway, after items had already failed or while one was half deleted: says so,
    /// instead of a plain "cancelled" that would hide them.
    #[error("{}", stopped(.partial.as_deref(), .failed))]
    Stopped {
        /// The item being deleted when it stopped, if part of it was already gone.
        partial: Option<String>,
        /// Items that failed before it stopped, in order.
        failed: Vec<ItemFailure>,
    },
    /// Some items' cloud pin state could not be changed; one "name: reason" line each.
    #[error("{}", cloud_failures(.failed))]
    CloudPin {
        /// Item names and why they failed, in order.
        failed: Vec<(String, OsError)>,
    },
    /// A Recycle Bin item to put back or purge is no longer where it was recorded.
    #[error("{}", t!("undo.missing", name = .name))]
    Missing {
        /// The item's name (or recorded location).
        name: String,
    },
    /// What an extraction made, to be undone, has changed since: none of it is removed.
    #[error("{}", t!("undo.extract_changed", name = .name))]
    ChangedSince {
        /// The folder it made.
        name: String,
    },
    /// Another program holds the clipboard.
    #[error("{}", t!("clip.busy"))]
    ClipboardBusy,
    /// There are no files to put on (or read from) the clipboard.
    #[error("{}", t!("clip.empty"))]
    ClipboardEmpty,
    /// Remote items that couldn't go on the clipboard as virtual files are too large to download
    /// for it.
    #[error("{}", t!("clip.remote_too_large"))]
    RemoteClipTooLarge,
    /// Clipboard memory could not be locked.
    #[error("{}", t!("clip.lock_failed"))]
    ClipboardLock,
    /// Global memory for clipboard or drag data was not available.
    #[error("HGLOBAL")]
    GlobalMemory,
    /// The thread that reads context menus could not start.
    #[error("{}", t!("menu.thread_start_failed"))]
    MenuThreadStart,
    /// The context menu thread has exited.
    #[error("{}", t!("menu.thread_gone"))]
    MenuThreadGone,
    /// The context menu thread did not reply.
    #[error("{}", t!("menu.thread_no_reply"))]
    MenuThreadNoReply,
    /// The menu session was replaced or released before an item was invoked.
    #[error("{}", t!("menu.expired"))]
    MenuExpired,
    /// The menu host process exited.
    #[error("{}", t!("menu.host_gone"))]
    HostGone,
    /// The menu host process could not be started (blocked by antivirus or policy).
    #[error("{}", t!("menu.host_blocked"))]
    HostBlocked,
    /// The menu host took too long and was stopped.
    #[error("{}", t!("menu.host_timeout"))]
    HostTimeout,
    /// Error text reported by the menu host process (`shell_host.rs`).
    #[error("{0}")]
    Host(String),
    /// A request to the menu host could not be encoded.
    #[error("{0}")]
    Encode(#[source] serde_json::Error),
    /// Connecting to or disconnecting a network share failed.
    #[error("{}", net_error_text(.0))]
    Net(#[from] NetError),
    /// A remote location (SFTP, WebDAV) failed.
    #[error(transparent)]
    Remote(#[from] arke_remote::RemoteError),
    /// A Windows-only feature asked for on a remote location.
    #[error("{}", t!("error.not_on_remote"))]
    NotOnRemote,
    /// Something asked for on an item in an archive that can't be done there, or not yet.
    #[error("{}", arke_core::archive_fs::not_available())]
    NotInArchive,
    /// Something didn't come out of an archive.
    #[error(transparent)]
    Taken(#[from] arke_core::archive_service::TakeError),
    /// Ejecting a drive failed.
    #[error("{}", eject_error_text(.0))]
    Eject(#[from] EjectError),
    /// "Verify after copy" found copies that differ from their source ("path: reason" each).
    #[error("{}", verify_failures(.failed))]
    Verify {
        /// Relative paths and what is wrong with each, in order.
        failed: Vec<String>,
    },
}

impl ShellError {
    /// Windows has no PDF component (a slimmed-down one answers "Class not registered" when
    /// asked for it): no PDF can be drawn, whatever the file (#1729).
    pub(crate) fn pdf_component_missing(&self) -> bool {
        matches!(self, Self::Os(e) if e.is_class_not_registered())
    }

    /// The user stopped it, or said no to a question it takes an answer to: nothing to report.
    pub(crate) const fn is_cancelled(&self) -> bool {
        matches!(
            self,
            Self::Remote(arke_remote::RemoteError::Cancelled)
                | Self::Taken(arke_core::archive_service::TakeError::Cancelled)
        )
    }
}

/// What went wrong with one item: "“a.txt” is in use by Microsoft Word (PID 1234)".
pub(crate) fn failure_text(failure: &ItemFailure) -> String {
    const APPS_SHOWN: usize = 2;
    let name = failure.name();
    let name = name.as_str();
    match failure.reason {
        FailReason::InUse if !failure.holders.is_empty() => {
            let mut apps = failure
                .holders
                .iter()
                .take(APPS_SHOWN)
                .map(|h| t!("fail.app_pid", app = h.app, pid = h.pid).into_owned())
                .collect::<Vec<_>>()
                .join(&t!("ops.list_separator"));
            if failure.holders.len() > APPS_SHOWN {
                apps.push_str(&t!(
                    "fail.more_apps",
                    count = failure.holders.len() - APPS_SHOWN
                ));
            }
            t!("fail.in_use_by", name = name, apps = apps)
        }
        FailReason::InUse => t!("fail.in_use", name = name),
        FailReason::AccessDenied => t!("fail.access_denied", name = name),
        FailReason::StillBusy => t!("fail.still_busy", name = name),
        FailReason::ReadOnly => t!("fail.read_only", name = name),
        FailReason::PathTooLong => t!("fail.too_long", name = name),
        FailReason::NameTooLong => t!("fail.name_too_long", name = name),
        FailReason::NoRecycleBin => t!("fail.no_recycle_bin", name = name),
        FailReason::TooBigForBin => t!("fail.too_big_for_bin", name = name),
        FailReason::BadName => t!("fail.bad_name", name = name),
        FailReason::BadNameInside => t!("fail.bad_name_inside", name = name),
        FailReason::DiskFull => t!("fail.disk_full", name = name),
        FailReason::TooBigForDrive => t!("fail.too_big_for_drive", name = name),
        FailReason::Offline => t!("fail.offline", name = name),
        FailReason::NameTaken => t!("fail.name_taken", name = name),
        FailReason::PropertiesLost => t!("fail.properties_lost", name = name),
        FailReason::DriveGone => {
            t!("error.path", path = name, error = t!("fail.drive_gone"))
        }
        FailReason::Gone | FailReason::Other => {
            t!("error.path", path = name, error = failure.detail)
        }
    }
    .into_owned()
}

/// The failure report: one item's reason, or a summary of several (see [`failures_summary`]),
/// then what to do about it.
pub(crate) fn items_failed(failed: &[ItemFailure]) -> String {
    items_failed_in(failed, &[])
}

/// [`items_failed`] for an operation on `roots` (the items the user picked): a failure inside a
/// picked folder is reported under that folder's name, not the name of the file deep inside it.
pub(crate) fn items_failed_in(failed: &[ItemFailure], roots: &[PathBuf]) -> String {
    let mut text = match failed {
        [one]
            if !is_internal_name(&one.name())
                && !roots
                    .iter()
                    .any(|r| r != &one.path && arke_core::path::is_within(&one.path, r)) =>
        {
            failure_text(one)
        }
        many => failures_summary_text(&failures_summary(many, roots)),
    };
    let any = |reasons: &[FailReason]| failed.iter().any(|f| reasons.contains(&f.reason));
    let hint = if any(&[FailReason::InUse]) {
        Some(t!("fail.hint_close"))
    } else if any(&[
        FailReason::NoRecycleBin,
        FailReason::TooBigForBin,
        FailReason::BadName,
        FailReason::BadNameInside,
    ]) {
        // Names the command, not its key: the key can be changed, and there is no settings here.
        Some(t!(
            "fail.hint_permanent",
            action = t!("cmd.delete_permanently")
        ))
    } else {
        None
    };
    if let Some(hint) = hint {
        text.push_str(&t!("fail.sentence_gap"));
        text.push_str(&hint);
    }
    text
}

/// Every failed item of a summarized failure, one line each ("a.txt is in use by Word"), and
/// whether the full list is open: the toast and the operation center show a summary and offer
/// this list behind it (#575).
#[derive(Clone, Debug)]
pub(crate) struct FailureList {
    pub(crate) lines: Arc<[String]>,
    pub(crate) open: bool,
}

/// The full list behind the summary of `error`: `None` unless more than one item failed (one
/// failure is told whole already).
pub(crate) fn failure_list(error: &ShellError) -> Option<FailureList> {
    let (ShellError::Items { failed } | ShellError::Stopped { failed, .. }) = error else {
        return None;
    };
    (failed.len() > 1).then(|| FailureList {
        lines: failed.iter().map(failure_text).collect(),
        open: false,
    })
}

/// Most names a failure summary lists before "and N more".
const SUMMARY_NAMES: usize = 3;

/// What a batch of failures comes down to, for one readable line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FailureSummary {
    /// How many items failed (every one, including those whose names aren't shown).
    pub(crate) count: usize,
    /// The reason most of them share (the first one to appear on a tie).
    pub(crate) reason: FailReason,
    /// The system's text for the first failure with that reason.
    pub(crate) detail: String,
    /// Names the user knows, at most [`SUMMARY_NAMES`], without repeats.
    pub(crate) names: Vec<String>,
    /// Known names left out of `names`.
    pub(crate) more: usize,
}

/// Whether `name` is one the user never gave the item: a Recycle Bin storage name (`$R...`,
/// `$I...`), a temporary file, or a hash (a long run of hex digits, as caches name their files).
/// These say nothing to the user, so reports leave them out; the log has them.
pub(crate) fn is_internal_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'$' && matches!(bytes[1], b'R' | b'I' | b'r' | b'i') {
        return true;
    }
    if name.starts_with("~$")
        || name.ends_with('~')
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("tmp"))
    {
        return true;
    }
    let stem = name.split('.').next().unwrap_or(name);
    stem.len() >= 12
        && stem
            .bytes()
            .all(|c| c.is_ascii_hexdigit() || c == b'-' || c == b'_')
        && stem.bytes().any(|c| c.is_ascii_digit())
        && stem.bytes().any(|c| c.is_ascii_alphabetic())
}

/// Counts `failed`, finds their most common reason and picks the names worth showing. A failure
/// inside one of `roots` counts under that root's name.
pub(crate) fn failures_summary(failed: &[ItemFailure], roots: &[PathBuf]) -> FailureSummary {
    let mut reasons: Vec<(FailReason, usize)> = Vec::new();
    for f in failed {
        match reasons.iter_mut().find(|(r, _)| *r == f.reason) {
            Some((_, n)) => *n += 1,
            None => reasons.push((f.reason, 1)),
        }
    }
    // The first of the most common: `max_by_key` would take the last on a tie.
    let reason = reasons
        .iter()
        .fold(None::<(FailReason, usize)>, |best, &(r, n)| match best {
            Some((_, m)) if m >= n => best,
            _ => Some((r, n)),
        })
        .map_or(FailReason::Other, |(r, _)| r);
    let detail = failed
        .iter()
        .find(|f| f.reason == reason && !f.detail.is_empty())
        .map_or_else(String::new, |f| f.detail.clone());
    let mut known: Vec<String> = Vec::new();
    for f in failed {
        let name = roots
            .iter()
            .find(|r| arke_core::path::is_within(&f.path, r))
            .map_or_else(
                || f.name(),
                |r| {
                    r.file_name().map_or_else(
                        || r.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    )
                },
            );
        if !name.is_empty() && !is_internal_name(&name) && !known.contains(&name) {
            known.push(name);
        }
    }
    let more = known.len().saturating_sub(SUMMARY_NAMES);
    known.truncate(SUMMARY_NAMES);
    FailureSummary {
        count: failed.len(),
        reason,
        detail,
        names: known,
        more,
    }
}

/// "3 items failed: no permission (a.txt, b.txt and 1 more)".
fn failures_summary_text(summary: &FailureSummary) -> String {
    let why = match summary.reason {
        FailReason::InUse => t!("fail.why_in_use").into_owned(),
        FailReason::AccessDenied => t!("fail.why_denied").into_owned(),
        FailReason::StillBusy => t!("fail.why_still_busy").into_owned(),
        FailReason::ReadOnly => t!("fail.why_read_only").into_owned(),
        FailReason::PathTooLong => t!("fail.why_too_long").into_owned(),
        FailReason::NameTooLong => t!("fail.why_name_too_long").into_owned(),
        FailReason::NoRecycleBin | FailReason::TooBigForBin => t!("fail.why_no_bin").into_owned(),
        FailReason::BadName | FailReason::BadNameInside => t!("fail.why_bad_name").into_owned(),
        FailReason::DiskFull => t!("fail.why_disk_full").into_owned(),
        FailReason::TooBigForDrive => t!("fail.why_too_big_for_drive").into_owned(),
        FailReason::Offline => t!("fail.why_offline").into_owned(),
        FailReason::NameTaken => t!("fail.why_name_taken").into_owned(),
        FailReason::PropertiesLost => t!("fail.why_properties_lost").into_owned(),
        FailReason::Gone => t!("fail.why_gone").into_owned(),
        FailReason::DriveGone => t!("fail.drive_gone").into_owned(),
        FailReason::Other if summary.detail.is_empty() => t!("fail.why_other").into_owned(),
        FailReason::Other => summary.detail.trim_end_matches('.').to_owned(),
    };
    let list = if summary.names.is_empty() {
        why
    } else {
        let mut names = summary.names.join(&t!("ops.list_separator"));
        if summary.more > 0 {
            names.push_str(&t!("fail.more_items", count = summary.more));
        }
        t!("fail.why_names", why = why, names = names).into_owned()
    };
    tn!("fail.many", summary.count, list = list).into_owned()
}

/// "Stopped before the end. “x” was only partly deleted; … 1 item failed: …".
fn stopped(partial: Option<&str>, failed: &[ItemFailure]) -> String {
    let mut parts = vec![t!("fail.stopped").into_owned()];
    if let Some(name) = partial {
        parts.push(t!("fail.partly_deleted", name = name).into_owned());
    }
    if !failed.is_empty() {
        parts.push(items_failed(failed));
    }
    parts.join(&t!("fail.sentence_gap"))
}

/// "Copies don't match: a.txt (different content), ..." with at most five names.
fn verify_failures(failed: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut names = failed
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if failed.len() > SHOWN {
        names.push_str(&t!("verify.more", count = failed.len() - SHOWN));
    }
    tn!("verify.failed", failed.len(), names = names).into_owned()
}

#[cfg(windows)]
impl From<windows::core::Error> for ShellError {
    fn from(e: windows::core::Error) -> Self {
        Self::Os(e.into())
    }
}

/// A platform call's failure, with the text Arke shows for it.
impl From<PlatformError> for ShellError {
    fn from(e: PlatformError) -> Self {
        match e {
            PlatformError::Os(e) => Self::Os(e),
            PlatformError::Io(e) => Self::Io(e),
            PlatformError::Path { path, source } => Self::Path { path, source },
            PlatformError::Unsupported => Self::Unsupported,
            PlatformError::Items { failed } => Self::Items { failed },
            PlatformError::Stopped { partial, failed } => Self::Stopped { partial, failed },
            PlatformError::Missing { name } => Self::Missing { name },
            PlatformError::ClipboardBusy => Self::ClipboardBusy,
            PlatformError::ClipboardEmpty => Self::ClipboardEmpty,
            PlatformError::ClipboardLock => Self::ClipboardLock,
            PlatformError::GlobalMemory => Self::GlobalMemory,
            PlatformError::MenuThreadStart => Self::MenuThreadStart,
            PlatformError::MenuThreadGone => Self::MenuThreadGone,
            PlatformError::MenuThreadNoReply => Self::MenuThreadNoReply,
            PlatformError::MenuExpired => Self::MenuExpired,
            PlatformError::HostGone => Self::HostGone,
            PlatformError::Host(text) => Self::Host(text),
            PlatformError::Encode(e) => Self::Encode(e),
            PlatformError::VirtualNone => {
                std::io::Error::other(t!("ops.virtual_none").into_owned()).into()
            }
            PlatformError::VirtualShort { got, size } => {
                let [got, size] = [got, size].map(arke_core::format::format_size);
                let message = t!("ops.virtual_short", got = got, size = size).into_owned();
                std::io::Error::other(message).into()
            }
            PlatformError::DropRefused => {
                std::io::Error::other(t!("ops.drop_refused").into_owned()).into()
            }
            PlatformError::VirtualFailed { name, error } => {
                let error = Self::from(*error);
                let message = t!("ops.virtual_failed", name = name, error = error).into_owned();
                std::io::Error::other(message).into()
            }
        }
    }
}

/// "name: reason" per failed item, one per line.
fn cloud_failures(failed: &[(String, OsError)]) -> String {
    failed
        .iter()
        .map(|(name, e)| format!("{name}: {}", e.message()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) label: String,
    pub(crate) path: PathBuf,
    pub(crate) kind: PlaceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "WSL and cloud sync roots are Windows'")
)]
pub(crate) enum PlaceKind {
    Folder(KnownFolder),
    /// `space` is (free, total) bytes, queried only for fixed local disks.
    Drive {
        remote: bool,
        space: Option<(u64, u64)>,
    },
    /// A WSL distro (`\\wsl.localhost\<name>`). WSL only starts when it is opened.
    Wsl,
    /// Cloud sync folders such as OneDrive (sync roots registered with Windows).
    Cloud,
    /// A phone or other portable device (`mtp://`, #292).
    Phone,
}

/// How cloud files are kept on this machine (`Shell::set_cloud_pin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloudPin {
    /// Always keep on this device; downloads anything not yet local.
    Keep,
    /// Free up space (online only).
    Free,
    /// Clear "always keep" and let the sync client decide.
    Default,
}

/// Known folder kind; picks the sidebar icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum KnownFolder {
    Profile,
    Desktop,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
}

/// What an icon of the system's own is of ([`Shell::system_icon`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SystemIcon {
    /// An ordinary folder.
    Folder,
    Known(KnownFolder),
    /// Files with this extension (lowercase, no dot; empty for none).
    Type(String),
    /// The drive with this root.
    Drive(PathBuf),
}

/// The operation that redoes `op` once its undo `undo` has run: it replays what actually completed
/// (a move or recycle cancelled halfway redoes only the items it reached). `None` for operations
/// that can't be redone (permanent delete).
pub(crate) fn redo_of(op: &FileOp, undo: &Undo) -> Option<FileOp> {
    use std::collections::HashSet;
    let done: Vec<PathBuf> = match undo {
        Undo::PutBack(items) => items.iter().map(|i| i.parent.join(&i.name)).collect(),
        Undo::Remove(_) => Vec::new(),
    };
    // Looked up once per source, in a set: in the list, recycling 20,000 files held the UI thread
    // for 8 s when it ended (20,000 × 20,000 path comparisons).
    let mut reached_set: HashSet<&Path> = done.iter().map(PathBuf::as_path).collect();
    // A folder merged into one of its name was moved item by item, each into a folder of its own:
    // the folder moves again as a whole, or its items would all land in the destination itself.
    if matches!(op, FileOp::Move { .. }) {
        let mut folders: HashSet<&Path> = HashSet::new();
        for item in &done {
            for folder in item.ancestors().skip(1) {
                if !folders.insert(folder) {
                    // So are the folders around it.
                    break;
                }
            }
        }
        reached_set.extend(folders);
    }
    let reached = |sources: &[PathBuf]| -> Vec<PathBuf> {
        let kept: Vec<PathBuf> = sources
            .iter()
            .filter(|s| reached_set.contains(s.as_path()))
            .cloned()
            .collect();
        if kept.is_empty() { done.clone() } else { kept }
    };
    match op {
        FileOp::Move { sources, dest } => {
            let sources = reached(sources);
            (!sources.is_empty()).then(|| FileOp::Move {
                sources,
                dest: dest.clone(),
            })
        }
        FileOp::Delete {
            paths,
            recycle: true,
        } => {
            let paths = reached(paths);
            (!paths.is_empty()).then_some(FileOp::Delete {
                paths,
                recycle: true,
            })
        }
        FileOp::Delete { recycle: false, .. } => None,
        FileOp::RenameMany { items } => {
            let items: Vec<_> = items
                .iter()
                .filter(|(path, _)| reached_set.contains(path.as_path()))
                .cloned()
                .collect();
            (!items.is_empty()).then_some(FileOp::RenameMany { items })
        }
        // A copy cancelled halfway: copy again the sources whose copies were made (same name),
        // or all of them when the copies were renamed ("x - Copy").
        FileOp::Copy { sources, dest } => {
            let made: HashSet<&std::ffi::OsStr> = match undo {
                Undo::Remove(paths) => paths.iter().filter_map(|p| p.file_name()).collect(),
                Undo::PutBack(_) => HashSet::new(),
            };
            let kept: Vec<PathBuf> = sources
                .iter()
                .filter(|s| s.file_name().is_some_and(|n| made.contains(n)))
                .cloned()
                .collect();
            Some(FileOp::Copy {
                sources: if kept.is_empty() {
                    sources.clone()
                } else {
                    kept
                },
                dest: dest.clone(),
            })
        }
        FileOp::Rename { .. } | FileOp::NewFolder { .. } | FileOp::NewFile { .. } => {
            Some(op.clone())
        }
    }
}

/// How a drag into another program (Windows drag and drop) ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only Windows' drag loop sees a drag come back")
)]
pub(crate) enum DragOutEnd {
    /// Dropped in another program, or cancelled. Arke's drag ends too.
    Finished,
    /// Dragged back into an Arke window. Windows drag and drop is cancelled and Arke's own drag resumes
    /// (the drop still picks move or copy as usual).
    Returned,
}

/// How asking a virtual machine's tools to bring over the files the clipboard lists ended (#678).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "only Windows asks a virtual machine's tools")
)]
pub(crate) enum BroughtOver {
    /// They are here now, for Arke to copy.
    Here(Vec<PathBuf>),
    /// The shell copied them itself after all.
    Copied,
    /// The user cancelled while they were coming; the tools finish in their own folder.
    Cancelled,
}

/// Why a drive that isn't locked can't be read (#1516).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only Windows tells why a drive can't be read")
)]
pub(crate) enum DriveFault {
    /// No file system Windows knows (a new stick, or one whose file system is lost).
    Unformatted,
    /// Windows' own words for the error: damaged, or not answering.
    Unreadable(String),
}

/// How a folder on this computer that couldn't be listed stands (#1069, #1085).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only Windows tells a folder's permissions apart")
)]
pub(crate) enum FolderAccess {
    /// Not refused by its permissions (it failed for another reason), or nothing can be done
    /// about it here (a network folder, Arke already runs as administrator): nothing to offer.
    #[default]
    NotDenied,
    /// Its permissions refuse the user, and an administrator can add the user to them for good,
    /// as File Explorer's Continue does.
    Grantable,
    /// Its permissions refuse the user, and it is one of Windows' own folders, whose permissions
    /// not even an administrator may change (or File Explorer offers nothing for it).
    Protected,
}

/// How "Get access permanently" ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only Windows grants access to a folder")
)]
pub(crate) enum AccessGrant {
    /// The user can open the folder now.
    Granted,
    /// The system's permission prompt was answered no: nothing changed.
    Declined,
    /// Windows refused even as administrator, or it is one of Windows' own folders: nothing
    /// changed.
    #[cfg_attr(
        all(not(windows), test),
        expect(dead_code, reason = "only Windows grants access to a folder")
    )]
    Protected,
}

/// `FILE_ATTRIBUTE_READONLY`.
pub(crate) const ATTR_READONLY: u32 = 0x1;
/// `FILE_ATTRIBUTE_HIDDEN`.
pub(crate) const ATTR_HIDDEN: u32 = 0x2;

/// The verbs of a Windows menu's items, submenus' too: what a log line says the menu held.
fn menu_verbs(entries: &[ShellMenuEntry]) -> Vec<String> {
    entries
        .iter()
        .flat_map(|e| match e {
            ShellMenuEntry::Item { verb: Some(v), .. } => vec![v.clone()],
            ShellMenuEntry::Submenu { children, .. } => menu_verbs(children),
            _ => Vec::new(),
        })
        .collect()
}

/// The one item a verb can be run on by its path alone ([`Shell::run_path_verb`]): a selection of
/// several items has no such way, as the verb must see them together.
fn direct_verb_target(paths: &[PathBuf]) -> Option<&Path> {
    match paths {
        [one] => Some(one.as_path()),
        _ => None,
    }
}

/// Runs the item with `verb` ("properties", ...) from the classic Windows menu of `paths`. The
/// menu process reads the menu, finds the item (including in submenus) and runs it, so third-party
/// code stays in that process. `Ok(false)` when the menu has no such item. Background thread.
pub(crate) fn run_menu_verb(
    shell: &(impl Shell + ?Sized),
    paths: &[PathBuf],
    verb: &str,
    owner: Option<WindowRef>,
) -> Result<bool, ShellError> {
    fn find(entries: &[ShellMenuEntry], verb: &str) -> Option<u32> {
        entries.iter().find_map(|e| match e {
            ShellMenuEntry::Item {
                id, verb: Some(v), ..
            } if v.eq_ignore_ascii_case(verb) => Some(*id),
            ShellMenuEntry::Submenu { children, .. } => find(children, verb),
            _ => None,
        })
    }
    let menu = shell.shell_menu(paths, false, false)?;
    let Some(id) = find(&menu.entries, verb) else {
        // Logged: the click does nothing then, and only the log can say why (#1188).
        let verbs = menu_verbs(&menu.entries);
        log::info!(
            "the Windows menu of {} has no \"{verb}\" item ({} items; verbs: {})",
            paths
                .first()
                .map_or_else(String::new, |p| p.display().to_string()),
            menu.entries.len(),
            verbs.join(", ")
        );
        shell.release_shell_menu(menu.session);
        return Ok(false);
    };
    shell.invoke_shell_menu(menu.session, id, (0, 0), owner)?;
    Ok(true)
}

/// The verb of "Share" in the Windows menu. It only works in the process whose window the menu is
/// in, so it isn't run in the menu host ([`Shell::share`]).
pub(crate) const SHARE_VERB: &str = "Windows.ModernShare";

/// The verb of "Pin to Start" in the Windows menu. Windows turns it down from any program but File
/// Explorer (#344), so its row adds the item to the Start menu's list of apps instead, where it can
/// be pinned ([`Shell::add_to_start`], #1050).
pub(crate) const PIN_TO_START_VERB: &str = "pintostartscreen";

/// What became of a question to a program about its marks ([`Shell::marks_from`]).
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "only Windows has programs that mark files")
)]
pub(crate) enum MarksAnswer {
    /// The mark of each item, in their order.
    Marks(Vec<Option<Arc<gpui::RenderImage>>>),
    /// It was asked and didn't answer in time: it is left alone this long.
    Silent(Duration),
    /// It wasn't asked: it is still left alone, for this long.
    Waiting(Duration),
    /// It is asked nothing more in this run.
    Off,
}

/// A program that marks files with something of its own ([`Shell::mark_sources`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MarkSource {
    /// What the program is called, "Google Drive".
    pub(crate) name: gpui::SharedString,
    /// Its marks are Git's or Subversion's, which Arke reads itself in a working copy.
    pub(crate) versions: bool,
}

pub(crate) trait Shell: Send + Sync + 'static {
    /// Last access time and space on disk of an item. Reads attributes only: a cloud file that is
    /// not on this device is never downloaded. Background thread.
    fn file_details(&self, path: &Path) -> FileDetails {
        let _ = path;
        FileDetails::default()
    }
    /// Folders pinned to Quick Access in Windows' File Explorer, in Explorer's order. `None` when
    /// they could not be read; `Some` of an empty list when none are pinned. Read only: Arke never
    /// changes Windows' Quick Access. Background thread.
    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        None
    }
    /// Sets the attribute bits in `set` and clears those in `clear` on each of `paths`, leaving
    /// every other bit alone. Stops at the first item that fails. Background thread.
    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        let _ = (paths, set, clear);
        Err(ShellError::Unsupported)
    }
    /// Friendly name of the program a file opens with ("Notepad"). Background thread.
    fn default_app(&self, path: &Path) -> Option<String> {
        let _ = path;
        None
    }
    /// Label, file system and cluster size of the drive at `root`. Background thread.
    fn volume_info(&self, root: &Path) -> Option<VolumeInfo> {
        let _ = root;
        None
    }
    /// Whether the file came from the internet and carries the mark Windows warns about
    /// (`Zone.Identifier`). Only looks for the mark; never for a cloud file that is not on this
    /// device. Background thread.
    fn is_blocked(&self, path: &Path) -> bool {
        let _ = path;
        false
    }
    /// Removes the internet mark ("Unblock"). Background thread.
    fn unblock(&self, path: &Path) -> Result<(), ShellError> {
        let _ = path;
        Err(ShellError::Unsupported)
    }
    /// Whether `folder` is shared on the network; `None` where it can't be (a file server's, a
    /// system without sharing). Background thread.
    fn network_shared(&self, folder: &Path) -> Option<bool> {
        let _ = folder;
        None
    }
    /// The system's window for choosing who `folder` is shared with on the network, over `owner`;
    /// returns once it is closed. Background thread.
    fn share_on_network(&self, folder: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        let _ = (folder, owner);
        Err(ShellError::Unsupported)
    }
    /// Windows' own Properties window for `paths`, with the pages only Windows has (security,
    /// sharing, previous versions, ...). Background thread.
    fn show_properties(
        &self,
        paths: &[PathBuf],
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        let from_menu = run_menu_verb(self, paths, "properties", owner);
        if matches!(from_menu, Ok(true)) {
            return Ok(());
        }
        // The item's menu had no Properties item or could not be read (a folder some extension
        // breaks the menu of, #1188): the shell is asked for the verb by the path instead, which
        // reads no menu.
        let Some(path) = direct_verb_target(paths) else {
            return from_menu.map(|_| ());
        };
        match self.run_path_verb(path, "properties") {
            Err(ShellError::Unsupported) => from_menu.map(|_| ()),
            other => other,
        }
    }
    /// Runs the shell's canonical `verb` on `path` by the path alone, with no context menu read
    /// (`ShellExecuteEx`), in the menu host where third-party code stays. Returns once the verb was
    /// started. Background thread.
    fn run_path_verb(&self, path: &Path, verb: &str) -> Result<(), ShellError> {
        let _ = (path, verb);
        Err(ShellError::Unsupported)
    }
    /// What File Explorer's double-click on the disc drive at `root` does when that isn't opening
    /// it (#2316: the program the disc's `autorun.inf` names), run in the menu host. `false` when
    /// the drive's default command is to open it, which the caller then does. Background thread.
    fn run_disc_default(&self, root: &Path) -> Result<bool, ShellError> {
        let _ = root;
        Ok(false)
    }
    /// Known folders and drive letters. Background thread; must not probe network drives.
    fn load_places(&self) -> Vec<Place>;
    /// The drives there are now, each with its kind as the system numbers it, to see whether one
    /// came or went (`drive_check.rs`): what the system has noted about them, no drive is read.
    /// The folders of the user's network locations, which are listed with them, count as drives that
    /// aren't connected. `None` when that isn't known, or where the system always says when one does (Linux).
    /// Background thread.
    fn drives_now(&self) -> Option<Vec<(PathBuf, u32)>> {
        None
    }
    /// Requeries (free, total) bytes for these drives (sidebar usage bars). Only asks for volume info, reads no files;
    /// drives that fail are omitted. Background thread.
    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        let _ = roots;
        Vec::new()
    }
    /// Opens a file with its default program. Background thread (runs shell extensions and other third-party code).
    /// `sort` is the order of the folder view it is opened from: viewers that step through the folder (Photos'
    /// previous and next) follow it, as when opened from File Explorer. `None` outside a folder view.
    fn open(&self, path: &Path, sort: Option<arke_core::SortSpec>) -> Result<(), ShellError>;
    /// Opens several files with their default programs, handing the files that share a program to
    /// it in one call, as File Explorer does for Enter on a selection (#747): a player gets them
    /// as one playlist in one window instead of one window each. Returns the files that failed,
    /// each with why. `paths` are files (not folders). Background thread, like [`Self::open`].
    fn open_many(
        &self,
        paths: &[PathBuf],
        sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        paths
            .iter()
            .filter_map(|path| Some((path.clone(), self.open(path, sort).err()?)))
            .collect()
    }
    /// Whether the system opens `path`, a file, with this Arke: its type's default program is
    /// Arke's own exe (#913). Handing such a file to [`Self::open`] only starts Arke with it again,
    /// so it is never handed over. Background thread.
    fn opens_with_arke(&self, path: &Path) -> bool {
        let _ = path;
        false
    }
    /// Whether the system shows `path`, an archive, as a folder in its file manager, or has no
    /// program for its type: then Arke goes into it instead of handing it over. Asked each time one
    /// is opened (a couple of registry reads), so a program chosen meanwhile counts at once.
    /// Background thread.
    fn opens_as_folder(&self, path: &Path) -> bool {
        let _ = path;
        false
    }
    /// Expands environment variables such as `%USERPROFILE%` and a leading `~`. Pure.
    fn expand_env(&self, input: &str) -> String;
    /// Local time for display. Pure.
    fn format_time(&self, time: SystemTime) -> String;
    /// Local time with the long date, for the details of one item (the preview pane, Properties).
    /// Pure.
    fn format_time_long(&self, time: SystemTime) -> String {
        self.format_time(time)
    }
    /// Short time for list columns: time only for today and yesterday, month and day this year, full date otherwise. Pure.
    fn format_time_short(&self, time: SystemTime) -> String {
        self.format_time(time)
    }

    /// Runs a file operation and returns when it finishes or is cancelled. Background thread: it shows system
    /// dialogs, loads shell extensions and may hit the network. `owner` is the dialog parent HWND.
    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError>;
    /// Like `file_op`, also returning how to undo the completed part (including after a cancel). Background thread.
    fn file_op_undoable(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        (self.file_op(op, owner), None)
    }
    /// Like `file_op_undoable` without the Windows progress window: progress goes to `progress` for Arke to draw,
    /// and setting `progress.cancel` stops it. A copy or move goes under its items' own names: one whose name is
    /// taken is refused, never replaced, and Windows shows no conflict dialog (`SettledOp::unchecked`). Background
    /// thread.
    fn file_op_tracked(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let _ = progress;
        self.file_op_undoable(op, owner)
    }
    /// Runs a copy or move whose name conflicts Arke has settled with the user (`explorer/conflicts.rs`): every
    /// item lands where `op` says, nothing asks, and a target taken by anything the user didn't choose to replace
    /// is refused and reported (`FailReason::NameTaken`), never written over. Otherwise as `file_op_tracked`.
    /// Background thread.
    fn file_op_settled(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>);
    /// Why `op` can't be done at all where its items are, said before anything is asked or done:
    /// a phone or other device that doesn't allow it (#737). `None` when nothing stands in the
    /// way. Background thread.
    fn refuses(&self, op: &FileOp) -> Option<ShellError> {
        let _ = op;
        None
    }
    /// Whether an operation on `paths` that was refused for lack of permission could go through
    /// as administrator (#586): Arke doesn't run as administrator already, and they are all on
    /// this computer (a network share or server has permissions of its own, and programs run as
    /// administrator don't see mapped drives). Reads no file, so it is fine on the UI thread.
    fn can_elevate(&self, paths: &[PathBuf]) -> bool {
        let _ = paths;
        false
    }
    /// Why the user may not make a new file (`files`) or a new folder (`folders`) in `folder`, when
    /// its permissions say so; `None` when they may, or when it can't be told. Writes nothing.
    /// Background thread.
    fn refuses_new(&self, folder: &Path, files: bool, folders: bool) -> Option<std::io::Error> {
        let _ = (folder, files, folders);
        None
    }
    /// Runs `op` as administrator: the system asks for permission (UAC), and that is the only
    /// window. Progress goes to `progress`, and setting `progress.cancel` stops it before the next
    /// item. Arke has settled every name conflict (`op` says where each item lands); an item whose
    /// name is taken after that stops the operation rather than replacing anything. Nothing is
    /// returned to undo: putting items back would need the permission again. Background thread.
    fn file_op_elevated(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        let _ = (op, owner, progress);
        Err(ShellError::Unsupported)
    }
    /// Drags files into another program via Windows drag and drop; returns on drop or cancel with how it ended.
    /// Call on the UI thread while the left button is down (the drag loop needs a thread with a window). No file system access.
    /// `image` is the cursor image from [`Shell::drag_image`]; if it is not ready only the cursor shows.
    /// `after_lost_press`: another program took the mouse in the middle of Arke's drag (Alt+Tab,
    /// #326). Arke, now in the background, can't read whether the button is still down, so the
    /// drag drops only once Windows has seen the button down (otherwise it is cancelled), and
    /// coming back over Arke doesn't hand it back (Arke's own drag is over).
    /// `offers` is what the program the drag ends in may do with them (the drop policy's
    /// [`crate::explorer::drop_policy::Op::HandOut`]).
    fn drag_out(
        &self,
        paths: &[PathBuf],
        offers: DragOffers,
        image: Option<&DragImage>,
        after_lost_press: bool,
    ) -> Result<DragOutEnd, ShellError> {
        let _ = (paths, offers, image, after_lost_press);
        Ok(DragOutEnd::Finished)
    }
    /// Starts [`Self::drag_out`] on systems where the drag runs in `window`'s own event loop
    /// (Linux: Wayland's and X11's drag and drop), so the call can't wait for the drop: how it
    /// ends comes through the receiver. `None`: the system has no such drag (or it couldn't
    /// start), and [`Self::drag_out`] runs the drag to its end instead. UI thread, while the
    /// button is down, outside GPUI's event dispatch.
    fn start_drag_out(
        &self,
        paths: &[PathBuf],
        offers: DragOffers,
        after_lost_press: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<flume::Receiver<DragOutEnd>> {
        let _ = (paths, offers, after_lost_press, window, cx);
        None
    }
    /// Whether another program's window is on top of `owner` at the cursor, such as a launcher
    /// toolbar or an always-on-top window: a drag over it belongs to Windows drag and drop even
    /// inside Arke's bounds (#128). UI thread, no file system access.
    fn covered_at_cursor(&self, owner: Option<WindowRef>) -> bool {
        let _ = owner;
        false
    }
    /// Whether Esc is down or was pressed since this was last asked, whoever got the key: Windows
    /// takes Ctrl+Esc for Start, so the window never sees the Esc that cancels a Ctrl drag.
    /// UI thread, no file system access.
    fn escape_pressed(&self) -> bool {
        false
    }
    /// The top-level window under the cursor and where the cursor is in its client area
    /// (physical pixels), for a tab dropped outside its window. `None` when unknown: the caller
    /// then works it out from window bounds. UI thread, no file system access.
    fn window_at_cursor(&self) -> Option<(WindowRef, (i32, i32))> {
        None
    }
    /// Builds the drag image. `base` is an existing thumbnail; falls back to the system icon. Background thread.
    fn drag_image(
        &self,
        base: Option<arke_core::thumbs::Thumbnail>,
        request: &DragImageRequest,
    ) -> Option<DragImage> {
        let _ = (base, request);
        None
    }
    /// Undoes a file operation. Background thread (shows system conflict and confirmation dialogs).
    fn undo(&self, undo: &Undo, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        let _ = (undo, owner);
        Err(ShellError::Unsupported)
    }
    /// Like `undo` without the Windows progress window: progress goes to `progress` (drawn by the progress center),
    /// and setting `progress.cancel` stops it. Background thread.
    fn undo_tracked(
        &self,
        undo: &Undo,
        owner: Option<WindowRef>,
        progress: &std::sync::Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        let _ = progress;
        self.undo(undo, owner)
    }
    /// The folders to watch to hear of every change to the Recycle Bin (items put in or taken out
    /// by any program), one per drive that has a bin, as of now: asked again each time the bin is
    /// listed, so a drive that got its bin since is covered. Background thread.
    fn recycle_bin_watch_dirs(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// Whether the Recycle Bin has an item on any drive, looking no further than the first.
    /// Background thread.
    fn recycle_bin_holds_any(&self) -> bool {
        false
    }
    /// Recycle Bin contents across all drives, handed to `found` a few items at a time as they are
    /// read (#660); `found` returns `false` to stop there. Returns how many records couldn't be
    /// read, and so are not among them. Read only. Background thread.
    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<usize, ShellError> {
        let _ = found;
        Ok(0)
    }
    /// Restores Recycle Bin items to their original location, recreating missing folders.
    /// Windows asks if a file with the same name already exists. Background thread.
    fn recycle_restore(
        &self,
        items: &[RecycledItem],
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        let back = items
            .iter()
            .map(|item| PutBack {
                now: item.now.clone(),
                parent: item.from.clone(),
                name: item.name.clone(),
            })
            .collect();
        self.undo(&Undo::PutBack(back), owner)
    }
    /// Moves Recycle Bin items out of the bin into the folder `dest`, as File Explorer does when
    /// they are dragged out or cut and pasted there: each keeps its original name. Windows asks if
    /// a file with the same name already exists there. Background thread.
    fn recycle_restore_to(
        &self,
        items: &[RecycledItem],
        dest: &Path,
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        let back = items
            .iter()
            .map(|item| PutBack {
                now: item.now.clone(),
                parent: dest.to_path_buf(),
                name: item.name.clone(),
            })
            .collect();
        self.undo(&Undo::PutBack(back), owner)
    }
    /// Reads the shell's IDs of Recycle Bin `items`, which a drag of them out of the window needs
    /// ([`Self::drag_out_recycled`]). Slow for a big bin: background thread, when the drag starts.
    fn recycle_drag_ids(&self, items: &[RecycledItem]) -> Result<RecycleIds, ShellError> {
        let _ = items;
        Ok(RecycleIds::default())
    }
    /// Drags Recycle Bin items into another program as the shell's own items, offering a move
    /// only (the bin has no copy). Like [`Self::drag_out`]: UI thread, while the button is down.
    fn drag_out_recycled(
        &self,
        ids: &RecycleIds,
        image: Option<&DragImage>,
        after_lost_press: bool,
    ) -> Result<DragOutEnd, ShellError> {
        let _ = (ids, image, after_lost_press);
        Ok(DragOutEnd::Finished)
    }
    /// Permanently deletes Recycle Bin items (their data and their bin records). Shows no Windows dialogs: the caller
    /// confirms first, progress goes to `progress` and setting `progress.cancel` stops before the next item. Items that
    /// fail are reported by name in `ShellError::Items` while the rest are still deleted. Background thread.
    fn recycle_purge(
        &self,
        items: &[RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        let _ = (items, progress);
        Err(ShellError::Unsupported)
    }
    /// Puts files on the system clipboard and returns the resulting clipboard sequence number.
    /// Background thread; retries while another program holds the clipboard.
    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError>;
    /// Reads files from the clipboard with the sequence number at read time; `None` if there are no files. Background thread.
    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError>;
    /// Reads virtual files from the clipboard (Remote Desktop, Outlook attachments, files in a zip
    /// folder), which have no `CF_HDROP` list on disk (#221); `None` if there are none. The
    /// thread must be set up for it (`platform::sys::clipboard_thread`) for as long as the result
    /// is used. Background thread.
    fn clipboard_virtual_files(&self) -> Result<Option<crate::platform::VirtualDrop>, ShellError> {
        Ok(None)
    }
    /// Puts remote items on the clipboard as virtual files (#529): other programs read their
    /// bytes from the server as they paste. Returns the clipboard sequence number. Downloads and
    /// lists nothing. Background thread.
    fn set_clipboard_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
    ) -> Result<u32, ShellError> {
        let _ = items;
        Err(ShellError::Unsupported)
    }
    /// `paths` as virtual files for another program, when some of them are in an archive and none
    /// is on the disk. Lists nothing.
    fn archive_items(&self, paths: &[PathBuf]) -> Option<Arc<crate::remote_shell::RemoteItems>> {
        let _ = paths;
        None
    }
    /// The files `paths` as files on the disk, for what reads only those: the ones in archives are
    /// unpacked to the download cache, all in one pass, and the others are returned as they are.
    /// `ask`: the user may be asked for an archive's password. Background thread.
    fn local_copies(
        &self,
        paths: &[PathBuf],
        ask: bool,
        progress: &OpProgress,
    ) -> Result<Vec<PathBuf>, ShellError> {
        let _ = (ask, progress);
        Ok(paths.to_vec())
    }
    /// The same for folders too, with copies that go when the result is dropped. Background
    /// thread.
    fn staged_copies(
        &self,
        paths: &[PathBuf],
        progress: &OpProgress,
    ) -> Result<crate::remote_shell::Staged, ShellError> {
        let _ = progress;
        Ok(crate::remote_shell::Staged::none_needed(paths.to_vec()))
    }
    /// Whether the file at `path` is in an archive and takes a password nobody has given yet. Asks
    /// nobody. Background thread.
    fn needs_password(&self, path: &Path) -> bool {
        let _ = path;
        false
    }
    /// Has the user asked for the password the archive item `path` takes, if any. Background
    /// thread.
    fn unlock_archive(&self, path: &Path) -> Result<(), ShellError> {
        let _ = path;
        Ok(())
    }
    /// Whether the remote items [`Shell::set_clipboard_remote`] put there with sequence number
    /// `seq` are still on the clipboard (programs reading a format can move the number on).
    /// Does not open the clipboard or block; UI thread safe.
    fn clipboard_is_remote(&self, seq: u32) -> bool {
        let _ = seq;
        false
    }
    /// Drags remote items into another program as virtual files, offering copy only; like
    /// [`Shell::drag_out`]. Their listing must be made already. A program that only takes files
    /// with a path has them downloaded once they are dropped on it, which `copies` hears of
    /// (#1433). UI thread.
    fn drag_out_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
        image: Option<&DragImage>,
        after_lost_press: bool,
        copies: &flume::Sender<crate::remote_shell::DropCopy>,
    ) -> Result<DragOutEnd, ShellError> {
        let _ = (items, image, after_lost_press, copies);
        Ok(DragOutEnd::Finished)
    }
    /// Clears the clipboard after a cut and paste, only if the sequence is still `seq` so later copies survive. Background thread.
    fn clear_clipboard_if(&self, seq: u32);
    /// Clipboard sequence number; changes on every content change. Does not open the clipboard or block; UI thread safe.
    fn clipboard_seq(&self) -> u32;
    /// Whether the clipboard has files, virtual ones included (format check only, clipboard not opened). UI thread safe.
    fn clipboard_has_files(&self) -> bool;
    /// Whether the clipboard has files with paths of their own, which virtual ones haven't: what
    /// a shortcut can lead to (#2462). A format check only. UI thread safe.
    fn clipboard_has_paths(&self) -> bool {
        self.clipboard_has_files()
    }
    /// Whether the clipboard has a picture or text, which Paste makes a new file of when there
    /// are no files (#675). A format check only: the clipboard is not opened or read. UI thread safe.
    fn clipboard_has_data(&self) -> bool {
        false
    }
    /// Whether Paste has something to paste: files, a picture or text. UI thread safe.
    fn clipboard_can_paste(&self) -> bool {
        self.clipboard_has_files() || self.clipboard_has_data()
    }
    /// The picture or text on the clipboard (#675); `None` if there is neither. Background thread.
    fn clipboard_data(&self) -> Result<Option<ClipboardData>, ShellError> {
        Ok(None)
    }

    /// Whether the path is on a local disk: internal, USB stick, SD card or RAM disk, but not a
    /// network or optical drive (thumbnails, folder sizes and cloud status are local only). Background thread.
    fn is_local_disk(&self, path: &Path) -> bool;
    /// Whether the path is on an internal fixed disk (not removable). Background thread.
    fn is_fixed_disk(&self, path: &Path) -> bool;
    /// Whether deleting `path` can go to the Recycle Bin. Windows has none on network shares, USB
    /// sticks and optical discs, and deletes there permanently. Reads local drive info only, so
    /// it is fine on the UI thread.
    fn has_recycle_bin(&self, path: &Path) -> bool {
        let _ = path;
        true
    }
    /// System icon (only requested for `.exe`, `.lnk`, `.ico`). Background thread (COM, may read the file).
    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail>;

    /// [`Self::file_icon`] for a file known to have been written over since its icon was last
    /// read: where the system keeps icons it made by name and would give the old one back, the
    /// icon is read from the file again (#2256).
    fn file_icon_again(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.file_icon(path, size)
    }

    /// The icon Windows has for files of type `ext` (lowercase, no dot) from the program
    /// registered for it; `None` when none is registered (the theme icon stays). Reads no file.
    /// `px` is the physical size it will be drawn at (the system's own frame for it is used when
    /// it has one; 0 for the largest available). Background thread.
    fn type_icon(&self, _ext: &str, _px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    /// The system's own icon for `of`, for one drawn `px` physical pixels wide (#500); `None`
    /// when it has none (Arke's stays). Reads no file but the icon's, and a local drive.
    /// Background thread.
    fn system_icon(&self, _of: &SystemIcon, _px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    /// The icon of the app that opens files of type `ext` (lowercase, no dot) by default, about
    /// `px` physical pixels wide, for the badge on Arke's own type icons (#280); `None` when no
    /// app is associated or its icon can't be read. Reads no file of that type. Background thread.
    fn app_icon(&self, _ext: &str, _px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    /// Windows' thumbnail of a video (a frame), fitted within `max_side`, made in a separate
    /// process. Background thread; may take seconds. `Ok(None)`: the file has none. `Err`: none
    /// could be asked for (the process can't start), which says nothing about the file.
    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        let _ = (path, max_side);
        Ok(None)
    }

    /// The thumbnail of an online-only cloud file (#1317), fitted within `max_side`, without
    /// downloading it: what the system's thumbnail cache holds, or what a sync client known to
    /// make thumbnails from its server (OneDrive) gives, which may say it is still getting one.
    /// Background thread. `Err`: none could be asked for, as for [`Self::video_thumbnail`].
    fn cloud_thumbnail(&self, path: &Path, max_side: u32) -> Result<CloudThumb, ShellError> {
        let _ = (path, max_side);
        Ok(CloudThumb::default())
    }

    /// The small picture a phone has of one of its photos or videos (#1009), undecoded. Background
    /// thread; the phone does one thing at a time, so it may take a while. `Ok(None)`: it has
    /// none, or `path` isn't on a phone.
    fn device_thumbnail(&self, path: &Path) -> Result<Option<Vec<u8>>, ShellError> {
        let _ = path;
        Ok(None)
    }

    /// A video's or audio file's details (frame size, length, bitrate), from the system's
    /// property handlers in a separate process, like [`Shell::video_thumbnail`]. Background
    /// thread. `Ok(None)`: nothing known. `Err`: the process can't start.
    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        let _ = path;
        Ok(None)
    }

    /// The version, description and maker a program or library carries (#865, #848), for files
    /// `arke_core::filetype::can_read_version` allows. Background thread. `None`: none.
    fn program_version(&self, path: &Path) -> Option<ProgramVersion> {
        let _ = path;
        None
    }

    /// The tags kept with the item at `path` itself (#312). Background thread.
    fn kept_tags(&self, path: &Path) -> Vec<Mark> {
        let _ = path;
        Vec::new()
    }

    /// Keeps the `now` tags with the item at `path`, beside those there that aren't `ours`. No
    /// failure to tell of where that can't be: Arke's own list has them. Background thread.
    fn keep_tags(&self, path: &Path, now: &[Mark], ours: &dyn Fn(&str) -> bool) {
        let _ = (path, now, ours);
    }

    /// The number the file system knows the item at `path` by, which stays when it is moved on
    /// its drive. Background thread.
    fn file_id(&self, path: &Path) -> Option<FileId> {
        let _ = path;
        None
    }

    /// Where the item numbered `id` is, which was at `last`. Background thread.
    fn locate(&self, id: FileId, last: &Path) -> Whereabouts {
        let _ = (id, last);
        Whereabouts::Unknown
    }

    /// The programs that mark files with something of their own (a sync client's check, the lock
    /// of one that encrypts files, #743). Background thread; none where the system has no such
    /// thing.
    fn mark_sources(&self) -> Vec<MarkSource> {
        Vec::new()
    }

    /// The marks the program at `source` in [`Self::mark_sources`] has for `items` of `dir` (their
    /// names and attributes), about `px` pixels wide. Background thread: it may take seconds.
    fn marks_from(
        &self,
        source: usize,
        dir: &Path,
        items: &[(Arc<str>, u32)],
        px: u32,
    ) -> MarksAnswer {
        let _ = (source, dir, px);
        MarksAnswer::Marks(vec![None; items.len()])
    }

    /// Calls `heard` when a program tells the system that an item in `dir` looks different now,
    /// until what this returns is dropped. Background thread.
    fn follow_marks(&self, dir: &Path, heard: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        let _ = (dir, heard);
        None
    }

    /// Plays a video in Quick Look (#37), in a separate process (`video_host.rs`): the session's
    /// reports say when it is ready, where each new frame is and whether it plays; dropping the
    /// session closes it. Never waits (the process starts on a thread of its own), so the UI
    /// thread may call it. `max` is the largest frame worth making, in device pixels. `None`:
    /// videos can't be played here, and Quick Look shows the poster frame.
    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        let _ = (path, max);
        None
    }

    /// The icon at `index` in an icon file or a program's resources (a folder's custom icon from
    /// its `desktop.ini`; a negative index is a resource id), `px` pixels wide: the frame made for
    /// that size, else the nearest larger one shrunk. Reads the file as data. Background thread.
    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        let _ = (path, index, px);
        None
    }

    /// "More options": reads the Windows context menu entries (including third-party shell extensions) for Arke to draw.
    /// With `background`, `paths` is one folder and the menu is its empty-space menu (New, Open in Terminal, ...).
    /// Shell extensions are loaded in a separate process (`shell_host.rs`), never in Arke itself. Background thread.
    /// The menu object stays alive there; later calls invoke an entry or release it by `session`.
    /// `extended`: Shift was held, so commands registered to show only then are included (#272).
    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<ShellMenu, ShellError>;
    /// Whether "More options" can be prefetched when the context menu opens. Only possible out of process;
    /// otherwise it is read when the user opens it.
    fn shell_menu_prefetch(&self) -> bool {
        true
    }
    /// Whether "More options" may hold anything for `items` (full path, whether it is a folder;
    /// with `background`, the one folder whose empty space it is), to leave it out when it can't.
    /// Answered from what is known already, without waiting: UI thread.
    fn has_shell_menu(&self, items: &[(PathBuf, bool)], background: bool) -> bool {
        let _ = (items, background);
        true
    }
    /// Invokes entry `id` from [`Shell::shell_menu`]; the menu is released afterwards. `client_point` is where the
    /// right click happened (physical pixels in Arke's client area); some commands open windows there. Background thread.
    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        client_point: (i32, i32),
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError>;
    /// Opens the system's share panel over `owner` for `files`, called `title` there, as
    /// [`SHARE_VERB`] in the Windows menu does for a window of File Explorer's. Returns at once.
    /// UI thread.
    fn share(
        &self,
        files: Vec<PathBuf>,
        title: &str,
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        let _ = (files, title, owner);
        Err(ShellError::Unsupported)
    }
    /// Releases the menu object when the menu closes without a choice. Fire and forget; UI thread safe.
    fn release_shell_menu(&self, session: u64);
    /// Fills and reads a submenu of menu `session` that was empty when the menu was read
    /// ([`ShellMenuEntry::Submenu`]'s `lazy`), as it is opened. Its items are invoked through
    /// `session` like the rest. Background thread.
    fn fill_shell_submenu(
        &self,
        _session: u64,
        _index: u32,
    ) -> Result<Vec<ShellMenuEntry>, ShellError> {
        Err(ShellError::Unsupported)
    }
    /// What kind of item a menu for `paths` is for, as packaged apps register their commands
    /// (`win_menu_parts::item_kind`: `Directory`, `.txt`...). Background thread.
    fn shell_menu_kind(&self, _paths: &[PathBuf], _background: bool) -> Option<String> {
        None
    }
    /// Item types a packaged app's command (class id `{...}`) is registered for, from its
    /// manifest (`platform/src/windows/packaged.rs`); empty when unknown. Background thread.
    fn packaged_item_types(&self, _clsid: &str) -> Vec<String> {
        Vec::new()
    }
    /// Whether the COM class `clsid` (`{...}`) of a context menu extension or a packaged app's
    /// command is registered on this PC, which an uninstalled program no longer is. `true` where
    /// that can't be told: a row is only taken out of the menu on a sure "no". Background thread.
    fn com_class_registered(&self, _clsid: &str) -> bool {
        true
    }
    /// Every packaged app's context menu command (`{...}`) registered for item kind `kind`
    /// (`win_packaged::commands`). Background thread.
    fn packaged_commands(&self, _kind: &str) -> Vec<String> {
        Vec::new()
    }
    /// Context menu extensions and registry commands that apply to `paths`, or the folder's
    /// empty space (`platform/src/windows/menu_parts.rs`). Background thread.
    fn shell_menu_handlers(
        &self,
        _paths: &[PathBuf],
        _background: bool,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        Ok(Vec::new())
    }
    /// One extension's menu, read on its own beside the whole menu, and how long that took.
    /// `group` is the Arke menu asking: older menus' extension menus are released. Invoked and
    /// released like [`Shell::shell_menu`]'s. Background thread.
    fn shell_menu_handler(
        &self,
        _paths: &[PathBuf],
        _background: bool,
        _extended: bool,
        _handler: &crate::shell::MenuHandler,
        _group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        Err(ShellError::Unsupported)
    }
    /// The packaged apps' commands registered for item kind `kind` itself (`.txt`, `Directory`,
    /// `Drive`, `Directory\Background`), not only for every file (`*`): the classic Windows
    /// menu brings most of those already, so only these are read beside every menu (#809).
    /// Background thread.
    fn packaged_commands_of_type(&self, _kind: &str) -> Vec<String> {
        Vec::new()
    }
    /// Class ids of the shell extensions and commands blocked for File Explorer
    /// (`Shell Extensions\Blocked`): left out of "More options" too (#731). Kept a few minutes
    /// by the platform. Background thread.
    fn blocked_shell_extensions(&self) -> Arc<[String]> {
        Vec::new().into()
    }
    /// The file types under "New" in a folder's menu (their `ShellNew` registrations, #735) and
    /// the shortcut. Reads every extension's key in the registry: a background thread, and the
    /// caller keeps it.
    fn new_file_types(&self) -> NewTypes {
        NewTypes::default()
    }
    /// Gives the file just made at `path` what its type starts with: a template's or the
    /// registry's bytes, or the type's command run on it (the shortcut wizard). Background
    /// thread.
    fn fill_new_file(&self, path: &Path, fill: &NewFill) -> Result<(), ShellError> {
        let _ = (path, fill);
        Err(ShellError::Unsupported)
    }
    /// The drag-and-drop handlers of the folder `folder` (`shellex\DragDropHandlers`), whose items
    /// File Explorer adds to the menu of a drop there with the right button. Background thread.
    fn shell_drop_handlers(
        &self,
        _folder: &Path,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        Ok(Vec::new())
    }
    /// One drag-and-drop handler's menu for `paths` let go on `folder`, and how long that took.
    /// `group` is the Arke menu asking, as for [`Shell::shell_menu_handler`]; its items are
    /// invoked and released the same way. Background thread.
    fn shell_drop_handler(
        &self,
        _paths: &[PathBuf],
        _folder: &Path,
        _handler: &crate::shell::MenuHandler,
        _group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        Err(ShellError::Unsupported)
    }
    /// Puts text on the clipboard ("Copy path"). Background thread.
    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError>;
    /// Opens in Windows Explorer, selecting the item when `select` is set. Background thread.
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError>;
    /// Whether `text` names a place that isn't a file-system folder (a Control Panel page, a
    /// virtual `shell:` folder, a `::{CLSID}` object), which only File Explorer shows (#504).
    /// Background thread.
    fn is_namespace_path(&self, text: &str) -> bool {
        let _ = text;
        false
    }
    /// Opens `target`, a place from [`Self::is_namespace_path`] as it was typed, in File Explorer
    /// (#504). Background thread.
    fn open_namespace_in_explorer(&self, target: &str) -> Result<(), ShellError> {
        let _ = target;
        Err(ShellError::Unsupported)
    }
    /// Hands the drive at `root` to File Explorer (a blank disc to burn, #470): while File
    /// Explorer keeps opening folders on it, "Open folders in Arke" leaves them to it.
    fn hand_drive_to_explorer(&self, root: &Path) {
        let _ = root;
    }
    /// Shortcut (`.lnk`) target and whether it is a folder. Uses the data stored in the link (`IShellLink`) without
    /// touching the target, so disconnected network targets do not hang. `None` for non-file-system targets
    /// (Control Panel, URLs, ...). Background thread.
    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        let _ = path;
        None
    }
    /// [`Self::shortcut_target`], with `None` where the shortcut didn't record whether its target is a folder.
    /// Background thread.
    fn shortcut_record(&self, path: &Path) -> Option<(PathBuf, Option<bool>)> {
        self.shortcut_target(path)
            .map(|(target, folder)| (target, Some(folder)))
    }
    /// Cloud files "Always keep on this device" / "Free up space", recursive for folders. The sync client does the
    /// actual download or eviction. Background thread.
    fn set_cloud_pin(&self, paths: &[PathBuf], pin: CloudPin) -> Result<(), ShellError> {
        let _ = (paths, pin);
        Err(ShellError::Unsupported)
    }
    /// Creates a shortcut in `dest` for each of `sources` (localized "<name> - Shortcut.lnk", numbered on collision)
    /// and returns the created paths. Background thread.
    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        let _ = (sources, dest);
        Err(ShellError::Unsupported)
    }
    /// Puts each of `sources` in the user's list of apps in the Start menu, as a shortcut named
    /// like the item, and returns the ones created: one that is there already isn't added again.
    /// Background thread.
    fn add_to_start(&self, sources: &[PathBuf]) -> Result<Vec<PathBuf>, ShellError> {
        let _ = sources;
        Err(ShellError::Unsupported)
    }
    /// Whether File Explorer's "Show recently used files" is on (not `ShowRecent` = 0 and not
    /// turned off by the "no recent documents history" policy). Home hides its recent files
    /// when it is off. Reads the registry only. Background thread.
    fn recent_files_enabled(&self) -> bool {
        true
    }
    /// Recent files from the Windows recent list, newest first, at most `limit`; folders excluded.
    /// Reads the stored link targets without touching them, so network files do not hang. Background thread.
    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        let _ = limit;
        Vec::new()
    }
    /// Takes `path` off the Windows recent list: deletes its shortcut(s) from the user's Recent
    /// folder, as File Explorer's "Remove from recent files" does. The file itself is not
    /// touched. Background thread.
    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        let _ = path;
        Err(ShellError::Unsupported)
    }
    /// Where the system keeps what [`Shell::recent_files`] and [`Shell::quick_access_pinned`]
    /// read, to watch it: the folder of the recent files' shortcuts, and the file File
    /// Explorer's Quick Access pins are kept in. `None` where they aren't files (they are then
    /// read again each time Arke's window is activated). Background thread.
    fn recent_items_paths(&self) -> Option<(PathBuf, PathBuf)> {
        None
    }
    /// Which physical drive `path` is on, for the operation queue: jobs on the same key run one
    /// after another. The default is the volume (`E:`, or `\\server\share` for network shares). Background thread.
    fn drive_key(&self, path: &Path) -> String {
        arke_core::watches::volume_key(path).unwrap_or_default()
    }
    /// Whether the drive can be ejected (USB, memory card, optical, external disk). Fast enough to call while opening a menu.
    fn is_ejectable(&self, root: &Path) -> bool {
        let _ = root;
        false
    }
    /// Whether the drive at `root` is an optical drive (CD, DVD, a mounted disc image): no disc
    /// access, fast enough to call while opening a menu.
    fn is_optical(&self, root: &Path) -> bool {
        let _ = root;
        false
    }
    /// Whether the drive at `root` is an optical drive holding a blank disc (or no disc, or a
    /// readable one): a few cheap system calls, asked before opening a drive so a blank disc isn't
    /// listed for many seconds (#470). Background thread.
    fn disc_media(&self, root: &Path) -> DiscMedia {
        let _ = root;
        DiscMedia::NotOptical
    }
    /// Windows' Format dialog for the drive at `root`, owned by `owner`. Background thread (the
    /// dialog is modal).
    fn format_drive(&self, root: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        let _ = (root, owner);
        Err(ShellError::Unsupported)
    }
    /// Windows' Disk Cleanup for the drive at `root`. Background thread.
    fn disk_cleanup(&self, root: &Path) -> Result<(), ShellError> {
        let _ = root;
        Err(ShellError::Unsupported)
    }
    /// What the local drive at `root` is, for its icon (#2421): a query or two that don't wake the
    /// disk. Background thread.
    fn drive_look(&self, root: &Path) -> crate::drive_looks::DriveLook {
        let _ = root;
        crate::drive_looks::DriveLook::default()
    }
    /// The icon the drive at `root` was given in the system (#1882), as the file that holds it and
    /// which of its icons: set for its letter, or, with `read_drive`, named by a file on it. `None`
    /// for a drive with the system's own. Background thread.
    fn drive_icon(&self, root: &Path, read_drive: bool) -> Option<(PathBuf, i32)> {
        let _ = (root, read_drive);
        None
    }
    /// The weights the installed font `family` comes in, lightest first (400 is regular), each
    /// with the font's name for it in `locale` where it has one. Background thread.
    fn font_weights(&self, family: &str, locale: &str) -> Vec<(u16, String)> {
        let _ = (family, locale);
        Vec::new()
    }
    /// Whether the drive at `root` is a BitLocker drive that is locked: its contents can't be
    /// listed until it is unlocked (#623). A few shell calls; background thread.
    fn is_drive_locked(&self, root: &Path) -> bool {
        let _ = root;
        false
    }
    /// Whether `root` is a mapped drive the system remembers but hasn't connected (#1972): listed,
    /// and connected when it is opened. From the system's own record, no network; background
    /// thread.
    fn is_drive_unconnected(&self, root: &Path) -> bool {
        let _ = root;
        false
    }
    /// Whether the system has the connection of the mapped drive `root` down as lost (#3029). It
    /// may only be idle: the drive is out of reach when it also doesn't answer. From the system's
    /// own record, no network; background thread.
    fn is_connection_lost(&self, root: &Path) -> bool {
        let _ = root;
        false
    }
    /// Why the drive at `root`, which couldn't be listed and isn't locked, can't be read (#1516):
    /// `None` when it can't be told. May take many seconds on a failing drive; background thread.
    fn drive_fault(&self, root: &Path) -> Option<DriveFault> {
        let _ = root;
        None
    }
    /// Windows' own unlock dialog for the locked drive at `root` (the shell's `unlock-bde` verb).
    /// Returns once the drive can be listed (`true`) or Arke gave up waiting for it (`false`: the
    /// dialog was closed, or is still open). Background thread.
    fn unlock_drive(&self, root: &Path) -> Result<bool, ShellError> {
        let _ = root;
        Err(ShellError::Unsupported)
    }
    /// How the folder at `path`, which couldn't be listed, stands: whether its permissions refuse
    /// the user and, if so, whether "Get access permanently" can help (#1085). Asked only after a
    /// listing failed; opens the folder once and reads its attributes and owner. Background
    /// thread.
    fn folder_access(&self, path: &Path) -> FolderAccess {
        let _ = path;
        FolderAccess::NotDenied
    }
    /// "Get access permanently" (#1085): after the system's permission prompt, adds the user to
    /// the permissions of the folder at `path`, and of what is inside it, as File Explorer's
    /// Continue does. Blocks until the prompt is answered and the change is done. Background
    /// thread.
    fn grant_folder_access(&self, path: &Path) -> Result<AccessGrant, ShellError> {
        let _ = path;
        Err(ShellError::Unsupported)
    }
    /// Ejects a drive (Safely Remove Hardware). Returns the reason if it is in use. Background thread.
    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        let _ = root;
        Err(ShellError::Unsupported)
    }
    /// Ejects a drive with the shell's own `eject` verb, as File Explorer's menu does, after
    /// [`Self::eject_drive`] was refused: when a program holds the drive Windows asks itself
    /// (Retry, Continue), and forcing it is its call, not Arke's. Background thread.
    fn eject_with_windows(&self, root: &Path) -> Result<(), ShellError> {
        let _ = root;
        Err(ShellError::Unsupported)
    }
    /// Whether [`Self::eject_with_windows`] is there to offer for a drive in use: Windows' eject
    /// asks itself what to do about the program holding the drive. Linux's desktops have no such
    /// question to hand over to (udisks only says the drive is busy), so there a drive in use
    /// offers Retry alone.
    fn ejects_with_windows(&self) -> bool {
        cfg!(windows)
    }
    /// Windows "Choose another app" dialog, as Explorer opens it, with "Always" (saved by
    /// Windows itself, never by Arke). Background thread.
    fn choose_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        let _ = (path, owner);
        Err(ShellError::Unsupported)
    }
    /// The apps Windows offers for `path`'s type in its "Open with" submenu (#821), in its order,
    /// with icons `icon_px` pixels wide. Empty when there are none or they can't be read.
    /// Background thread.
    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<TypeApp> {
        let _ = (path, icon_px);
        Vec::new()
    }
    /// Opens `path` with the app Windows names `id` (a [`TypeApp::id`] from [`Self::type_apps`]),
    /// as File Explorer's "Open with" submenu does. `sort` is the order of the folder view it is
    /// opened from, as for [`Self::open`] (#2172). `Ok(false)` when Windows no longer offers that
    /// app for the type. Background thread.
    fn open_with_type_app(
        &self,
        path: &Path,
        id: &str,
        sort: Option<arke_core::SortSpec>,
    ) -> Result<bool, ShellError> {
        let _ = (path, id, sort);
        Err(ShellError::Unsupported)
    }
    /// Windows' "How do you want to open .xxx files from now on?" chooser, as File Explorer's
    /// Properties "Change..." shows it: the pick becomes the default app of the file type, and
    /// nothing is opened. Background thread.
    fn set_default_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        let _ = (path, owner);
        Err(ShellError::Unsupported)
    }
    /// Whether [`Self::set_default_app`] works here: Properties offers "Change..." only then. The
    /// Linux desktops have no chooser for a type's default app that a program can ask for.
    fn sets_default_app(&self) -> bool {
        cfg!(windows)
    }
    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        let _ = dir;
        Err(ShellError::Unsupported)
    }
    /// Runs a command line in `dir` (typing `cmd`, `powershell`, `bash`, `wt`, `code .` in the path bar, like Explorer's
    /// address bar). The first word is the program (resolved via PATH and App Paths), the rest are arguments. Background thread.
    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        let _ = (command_line, dir);
        Err(ShellError::Unsupported)
    }
    /// Starts `program` with `args` as its command line, as is (`external.rs` quotes the paths in
    /// it): directly, never through a shell. Returns once it has started. Background thread.
    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        let _ = (program, args);
        Err(ShellError::Unsupported)
    }
    /// Starts one of the user's own commands (`custom_commands.rs`) in `dir`: `program`, a
    /// program, a script or a name on `PATH`, with `args` as its command line. Returns once it
    /// has started. Background thread.
    fn run_command(
        &self,
        program: &Path,
        args: &std::ffi::OsStr,
        dir: &Path,
    ) -> Result<(), ShellError> {
        let _ = (program, args, dir);
        Err(ShellError::Unsupported)
    }
    /// Starts `program` (a program, a batch script or a shortcut to one) with `files` as its
    /// arguments, as File Explorer does for files dropped on it (#458). Returns once it has
    /// started. Background thread.
    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        let _ = (program, files);
        Err(ShellError::Unsupported)
    }
    /// Writes one line to the named pipe `pipe` (`\\.\pipe\...`) and closes it, for the external
    /// preview program (`external.rs`). A pipe that doesn't exist is `Io` with `NotFound`, at
    /// once; a busy one is waited for a short while. Background thread.
    fn write_pipe(&self, pipe: &str, line: &str) -> Result<(), ShellError> {
        let _ = (pipe, line);
        Err(ShellError::Unsupported)
    }
    /// Local (year, month, day, hour, minute, second), for archive modification times. Pure.
    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        let _ = time;
        None
    }
    /// Decodes non-UTF-8 archive entry names with the system ANSI code page (Big5 on Traditional Chinese Windows). Pure.
    fn decode_ansi(&self, bytes: &[u8]) -> String;
    /// The local drive holding `path` is solid state, where reading or writing many files at once
    /// beats one after another (a zip is extracted on several threads). `false` when unknown.
    /// Background thread.
    fn solid_state(&self, path: &Path) -> bool {
        let _ = path;
        false
    }

    /// Network location checks (probing servers, mapped drives). `None` disables probing and network folder tracking (tests).
    fn net_probe(&self) -> Option<std::sync::Arc<dyn arke_core::net::NetProbe>> {
        None
    }
    /// Connects to a share (log in, or map a drive letter). On failure returns a user-facing reason. Background thread.
    /// The password is only used for this call and never persisted to the registry ("Reconnect at sign-in" is not set).
    /// `Ok(Some(code))`: connected, but the credentials could not be remembered (Windows' error).
    fn net_connect(&self, request: &NetConnect) -> Result<Option<u32>, ShellError> {
        let _ = request;
        Err(ShellError::Unsupported)
    }
    /// Whether [`Self::net_connect`] works here: "Add network location" offers a shared folder
    /// (SMB) only then, and `smb://` or `\\server\share` typed in the path bar says so when it
    /// doesn't. Windows connects to them itself, Linux through gvfs when `gio` is there; a share
    /// the system has mounted is listed under Network either way.
    fn connects_smb(&self) -> bool {
        cfg!(windows)
    }
    /// Whether SMB shares are folders of their own here, mounted by [`Self::net_connect`] (Linux:
    /// gvfs), rather than paths Arke opens as they are (Windows): a typed address is then opened
    /// in its folder ([`Self::smb_folder`]), or asks to sign in first.
    fn mounts_smb(&self) -> bool {
        false
    }
    /// The folder a typed SMB address (`\\server\share\a`, `smb://server/share/a`) is shown in
    /// where shares are mounted ([`Self::mounts_smb`]), once its share is; `None` otherwise. Reads
    /// the names of the local folder the mounts are in, never the share.
    fn smb_folder(&self, address: &str) -> Option<PathBuf> {
        let _ = address;
        None
    }
    /// Disconnects a network drive (`Z:\`). Background thread.
    fn net_disconnect(&self, drive: &Path) -> Result<(), ShellError> {
        let _ = drive;
        Err(ShellError::Unsupported)
    }
    /// Adds the share `\\server\share` to the user's network locations, as File Explorer's "Add a
    /// network location" does, so it is listed under Network under its own name without taking a
    /// drive letter (#1291). Background thread.
    fn add_network_location(&self, share: &Path) -> Result<(), ShellError> {
        let _ = share;
        Err(ShellError::Unsupported)
    }
    /// The folders of the user's network locations that lead to `target`: deleting them takes it
    /// out of the network locations, as deleting one in File Explorer does (#3074). Background
    /// thread; the target isn't contacted.
    fn network_locations_to(&self, target: &Path) -> Vec<PathBuf> {
        let _ = target;
        Vec::new()
    }
    /// Start at Windows sign-in by adding or removing a shortcut in the user's Startup folder, no registry.
    /// Background thread.
    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        let _ = on;
        Ok(())
    }
    /// Adds or removes Arke's Start menu shortcut (a file in the user's Start menu folder, no
    /// registry). Background thread.
    fn set_start_menu(&self, on: bool) -> Result<(), ShellError> {
        let _ = on;
        Ok(())
    }
    /// The ID Arke's windows go by on the taskbar (Windows: the AppUserModelID), `None` where
    /// there is none.
    fn taskbar_app_id(&self) -> Option<String> {
        None
    }
    /// Gives Arke's pinned shortcuts [`Self::taskbar_app_id`] (Windows: those made before Arke
    /// had it, #589), so they share the taskbar button of its windows; how many changed.
    /// Background thread.
    fn update_pinned_shortcuts(&self) -> Result<usize, ShellError> {
        Ok(0)
    }
    /// Windows "Map network drive" dialog. Returns `true` if a drive was mapped, `false` on cancel. Background thread.
    fn map_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        let _ = owner;
        Ok(false)
    }
    /// Windows "Disconnect network drive" dialog. Returns `true` if a drive was disconnected. Background thread.
    fn disconnect_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        let _ = owner;
        Ok(false)
    }
    /// Windows "Open" dialog for one existing file, owned by `owner`; `None` on cancel. Shown in
    /// a separate process so its shell extensions never load into Arke (`platform/src/windows/picker.rs`).
    /// Blocks until the dialog closes; background thread.
    fn pick_file(
        &self,
        request: &PickRequest,
        owner: Option<WindowRef>,
    ) -> Result<Option<PathBuf>, ShellError> {
        let _ = (request, owner);
        Err(ShellError::Unsupported)
    }
    /// Renders page `page` (0-based) of a PDF to fit within `max` (device pixels), with the
    /// built-in Windows PDF renderer. Never call it on a cloud placeholder: reading would download
    /// the file. Background thread.
    fn render_pdf(&self, path: &Path, page: u32, max: (u32, u32)) -> Result<PdfRender, ShellError> {
        let _ = (path, page, max);
        Err(ShellError::Unsupported)
    }
    /// The first page of a PDF as a thumbnail fitted within `max_side`, for file lists. Where
    /// the shell can, it renders in a separate process so a malformed file can't stall or crash
    /// Arke; the default renders in this one. Background thread. `Ok(None)`: no thumbnail.
    fn pdf_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        Ok(self
            .render_pdf(path, 0, (max_side, max_side))
            .ok()
            .map(|r| r.image))
    }
    /// Sync state of one folder's items from the Cloud Files API. `items` are the names worth a
    /// per-item read (local placeholders, see `Entry::wants_sync_check`). Reads attributes and
    /// placeholder info only: nothing is downloaded and the sync client isn't woken. Background
    /// thread.
    fn cloud_scan(&self, dir: &Path, items: &[Arc<str>]) -> CloudScan {
        let _ = (dir, items);
        CloudScan::default()
    }
    /// Of `plain` (items of `dir`, a folder inside a sync root, whose listed attributes say they
    /// aren't placeholders), the ones that really aren't (not synced), and the placeholders among
    /// them the sync client hasn't marked in sync. A listing can give a placeholder without its
    /// reparse point attribute (#319). Reads placeholder info only, nothing is downloaded.
    /// Background thread.
    fn cloud_verify(&self, dir: &Path, plain: Vec<Arc<str>>) -> (Vec<Arc<str>>, Vec<Arc<str>>) {
        let _ = dir;
        (plain, Vec::new())
    }
    /// Of `items` in `dir` (inside a sync root; the flag is whether the item is a folder), the
    /// ones whose state their attributes don't tell: uploading or holding something uploading (a
    /// folder's own Cloud Files state says in sync meanwhile, and a file the sync client hasn't
    /// taken over has none, #619), and folders holding something online-only. One property read
    /// per item; one that can't be read is left out. Background thread.
    fn cloud_item_states(
        &self,
        dir: &Path,
        items: &[(Arc<str>, bool)],
    ) -> Vec<(Arc<str>, arke_core::entry::CloudSync)> {
        let _ = (dir, items);
        Vec::new()
    }
    /// Tells the shell that the pane `slot` shows `visit.dir`, a folder inside a cloud sync root,
    /// the way File Explorer announces every folder it opens: some sync clients only fill a folder
    /// with its online-only items once a shell window shows it (#319, `platform/src/windows/folder_visit.rs`). The
    /// announcement lasts until the next call for the same pane; `None`: the pane left the folder
    /// (or closed). Names the folder only, nothing is downloaded. Returns at once (the
    /// announcement runs on its own thread), so it may be called on the UI thread.
    fn folder_visit(&self, slot: u64, visit: Option<FolderVisit>) {
        let _ = (slot, visit);
    }
    /// F5 on the folder the pane `slot` announced with [`Self::folder_visit`]: the shell is told
    /// of the visit again, on the same announcement, so a sync client that fills a folder when a
    /// shell window navigates to it hears of it again. Nothing when the pane announces nothing.
    /// Returns at once.
    fn folder_revisit(&self, slot: u64) {
        let _ = slot;
    }
    /// The system's default sound, for a key that did nothing: typing in the file list when no
    /// name matches (#1693). Nothing where the system has none. Returns at once, so it may be
    /// called on the UI thread.
    fn beep(&self) {}
}

/// Shortcut file name such as `notes.txt - Shortcut.lnk` (localized; drive roots use the letter),
/// or as File Explorer's settings say (`naming`: its `link` value and `ShortcutNameTemplate`).
/// Adds a number when `taken` reports the name exists.
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "shortcut files (.lnk) are Windows'")
)]
pub(crate) fn shortcut_path(
    source: &Path,
    dest: &Path,
    naming: &(Option<Vec<u8>>, Option<String>),
    taken: impl Fn(&Path) -> bool,
) -> PathBuf {
    let (link, template) = naming;
    let usual = |name: &str| t!("dnd.shortcut_name", name = name).into_owned();
    shortcut_path_named(
        source,
        dest,
        |name| shortcut_label(name, link.as_deref(), template.as_deref(), usual),
        taken,
    )
}

/// The name of a shortcut to `name`, without `.lnk`: by the `template` set for them (such as
/// `"%s.lnk"`), else `name` alone where `link` says no suffix (it begins with four zero bytes),
/// else `usual`.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "shortcut files (.lnk) are Windows'")
)]
pub(crate) fn shortcut_label(
    name: &str,
    link: Option<&[u8]>,
    template: Option<&str>,
    usual: impl Fn(&str) -> String,
) -> String {
    let from_template = template.and_then(|template| {
        let template = template.trim().trim_matches('"');
        if !template.to_ascii_lowercase().ends_with(".lnk") {
            return None;
        }
        let (before, after) = template[..template.len() - 4].split_once("%s")?;
        // Nothing else to fill in, and nothing a file name can't have.
        let odd = |c| "%\\/:*?\"<>|".contains(c);
        (!before.contains(odd) && !after.contains(odd)).then(|| format!("{before}{name}{after}"))
    });
    match from_template {
        Some(label) => label,
        None if link.is_some_and(|value| value.starts_with(&[0; 4])) => name.to_owned(),
        None => usual(name),
    }
}

/// What an item is called in the Start menu's list of apps: a file goes without its extension.
#[cfg_attr(not(windows), expect(dead_code, reason = "the Start menu is Windows'"))]
pub(crate) fn app_name(name: &str, is_dir: bool) -> String {
    match name.rsplit_once('.') {
        Some((stem, _)) if !is_dir && !stem.is_empty() => stem.to_owned(),
        _ => name.to_owned(),
    }
}

/// [`shortcut_path`] with the naming pattern from `label`, so tests do not depend on the locale.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "shortcut files (.lnk) are Windows'")
)]
pub(crate) fn shortcut_path_named(
    source: &Path,
    dest: &Path,
    label: impl Fn(&str) -> String,
    taken: impl Fn(&Path) -> bool,
) -> PathBuf {
    let name = source.file_name().map_or_else(
        || {
            source
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .replace([':', '\\', '/'], "")
        },
        |n| n.to_string_lossy().into_owned(),
    );
    let base = label(&name);
    let mut path = dest.join(format!("{base}.lnk"));
    let mut n = 2;
    while taken(&path) {
        path = dest.join(format!("{base} ({n}).lnk"));
        n += 1;
    }
    path
}

#[cfg(test)]
mod direct_verb_tests {
    use super::*;

    #[test]
    fn only_a_single_item_is_run_by_its_path() {
        let one = [PathBuf::from(r"C:\Users\someone")];
        assert_eq!(
            direct_verb_target(&one),
            Some(Path::new(r"C:\Users\someone"))
        );
        assert_eq!(direct_verb_target(&[]), None);
        let two = [PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")];
        assert_eq!(direct_verb_target(&two), None);
    }

    /// A command the shell lacks (Choose another app, Change...) says so in words of its own, not
    /// the ones of Undo (#2306).
    #[test]
    fn an_unsupported_command_has_a_text_of_its_own() {
        let text = ShellError::Unsupported.to_string();
        assert_eq!(text, t!("error.unsupported"));
        assert!(!text.is_empty() && !text.contains("Undo"), "{text}");
    }
}
