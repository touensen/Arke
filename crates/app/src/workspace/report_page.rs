// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings > About > Report a problem: collects version, Windows build, how Arke is installed, its
//! memory, main settings, the security software, the drives and recent log lines into text that
//! can be copied, saved, or used to open a prefilled GitHub issue.
//!
//! - What describes the PC (install, memory, security software, drives) is read only while the
//!   report is prepared, see `diagnostics`.
//! - Opening an issue needs a GitHub account; without one, copy or save and send it another way.
//! - Personal details are taken out first (`arke_core::scrub`): the profile folder becomes
//!   `%USERPROFILE%`, the account and computer names `<user>` and `<pc>`, servers `<server>`, and
//!   by default the names of files and folders `***`. The card shows the exact text that is copied
//!   or saved; saving it as a file is the way to edit it before sending. Of one too long to paste
//!   on GitHub, the copy leaves out the oldest log lines, and the card says so.
//! - The URL only carries environment and settings (GitHub limits URL length). The full report goes
//!   to the clipboard for the user to paste.
//! - Log reading, file writes and clipboard access run on background threads.

use gpui::{App, Context, SharedString, div, prelude::*, svg};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use super::Workspace;
use super::settings_panel::{SettingsEvent, SettingsPanel, expander, readable, report_summary};
use super::update_page::{button, open_url};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::build_info;
use crate::settings::{Settings, SettingsStore};
use crate::theme;

mod diagnostics;

/// Most bytes of recent log to include (a few minutes of a busy session; the issue URL keeps
/// fewer, see `issue_url`, and so may the clipboard, [`to_paste`]). The log files hold 512 KB each.
const LOG_BYTES: usize = 128 * 1024;

/// Most characters of a report copied to be pasted (#1584). GitHub turns away an issue of more than
/// 65,536; the rest is for the form's other fields and what the reporter writes.
const MAX_PASTE: usize = 55_000;

/// Where a report can also be sent, for people without a GitHub account.
const SUPPORT_EMAIL: &str = "service@koimsurai.com";

/// Result of the last action, shown in the card: a message or the error text.
#[derive(Clone, Default)]
pub(crate) struct ReportNote(pub(super) Option<Result<String, String>>);

/// The report as it will be sent, prepared in the background and shown in the card.
#[derive(Clone)]
pub(crate) struct ReportDraft {
    /// Replace file and folder names with `***`.
    mask_names: bool,
    include_log: bool,
    /// `None` before the card was first opened.
    text: Option<String>,
    /// How many characters it has: past [`MAX_PASTE`] the copy is shorter than the text.
    length: usize,
    /// Bumped by every refresh so an older preparation can't overwrite a newer one.
    generation: u64,
    loading: bool,
}

impl Default for ReportDraft {
    fn default() -> Self {
        Self {
            mask_names: true,
            include_log: true,
            text: None,
            length: 0,
            generation: 0,
            loading: false,
        }
    }
}

impl ReportDraft {
    fn ready(&mut self, text: String) {
        self.length = text.chars().count();
        self.text = Some(text);
        self.loading = false;
    }
}

impl gpui::Global for ReportDraft {}

fn draft(cx: &App) -> ReportDraft {
    cx.try_global::<ReportDraft>().cloned().unwrap_or_default()
}

/// Who the report must not name: from the environment.
fn identity() -> arke_core::scrub::Identity {
    arke_core::scrub::Identity::from_env()
}

/// The window the report is about, as it is known on the UI thread when the report is prepared:
/// the report's own thread can't ask GPUI. With it, what Arke holds then (for the memory lines).
#[derive(Clone, Copy, Debug, Default)]
struct WindowFacts {
    /// How GPUI draws it.
    shown: Option<diagnostics::ShownWindow>,
    /// The system's handle of it, for what the system says about it.
    native: Option<crate::shell::WindowRef>,
    /// What Arke holds in all its windows.
    held: diagnostics::Held,
}

/// What Arke holds now in all its windows: the panes and what they list, their subfolder searches,
/// the decoded and compressed thumbnails. Counts each keeps as it goes, read here: walks no folder
/// or list. UI thread.
fn memory_held(cx: &App) -> diagnostics::Held {
    let mut held = diagnostics::Held::default();
    for window in cx.windows() {
        let Some(workspace) = window.downcast::<super::Workspace>() else {
            continue;
        };
        let Ok(workspace) = workspace.read(cx) else {
            continue;
        };
        for pane in workspace.tabs.iter().flat_map(|tab| &tab.panes) {
            let (listed, search) = pane.view.read(cx).memory_held();
            held.panes += 1;
            held.listed += listed;
            held.search_items += search.items();
            held.search_bytes += search.bytes();
        }
    }
    if let Some(media) = crate::media::MediaStore::existing(cx) {
        (held.decoded_bytes, held.decoded) = media.read(cx).decoded_memory();
    }
    held.compressed_bytes = crate::media::thumb_cache().memory_bytes();
    held
}

/// The active window's facts, for the display lines of the report. UI thread, outside a window's
/// own update.
fn window_facts(cx: &mut App) -> WindowFacts {
    cx.active_window()
        .and_then(|handle| {
            handle
                .update(cx, |_, window, _| {
                    let size = window.viewport_size();
                    WindowFacts {
                        shown: Some(diagnostics::ShownWindow {
                            viewport: (f32::from(size.width), f32::from(size.height)),
                            scale: window.scale_factor(),
                        }),
                        native: crate::shell::window_ref(window),
                        held: diagnostics::Held::default(),
                    }
                })
                .ok()
        })
        .unwrap_or_default()
}

/// The report as sent: composed, then scrubbed. Runs on a background thread.
fn prepare(s: &Settings, with_log: bool, mask_names: bool, window: WindowFacts) -> String {
    arke_core::scrub::scrub(
        &compose(s, with_log, true, mask_names, window),
        &identity(),
        mask_names,
    )
}

/// Why copying or saving the report failed.
#[derive(Debug, thiserror::Error)]
enum ReportError {
    /// There is no Downloads folder to save into.
    #[error("{}", t!("backup.no_folder"))]
    NoFolder,
    /// The report file could not be written.
    #[error("{0}")]
    Write(#[source] std::io::Error),
    /// The clipboard could not be set.
    #[error(transparent)]
    Clipboard(#[from] crate::shell::ShellError),
}

impl gpui::Global for ReportNote {}

/// Version, system and language.
fn environment() -> String {
    let label = if cfg!(target_os = "linux") {
        "System"
    } else {
        "Windows"
    };
    format!(
        "- Arke: {}\n- {label}: {}\n- Installed from: {}\n- Locale: {}\n",
        build_info::describe(),
        system_version(),
        installed_from(crate::update::package_manager()),
        &*rust_i18n::locale()
    )
}

/// Where this copy came from, so a report about a package made elsewhere can be told apart: the
/// package manager that owns it, or Arke's own download, which updates itself.
fn installed_from(manager: Option<crate::update::PackageManager>) -> &'static str {
    manager.map_or("Arke's download (updates itself)", |manager| manager.name())
}

/// The system's version for the report and the issue form's version field: Windows' build, or on
/// Linux the distribution, kernel, desktop and session (`Ubuntu 24.04.1 LTS, kernel
/// 6.8.0-45-generic, GNOME on Wayland`). Reads files on Linux: background thread.
fn system_version() -> String {
    #[cfg(target_os = "linux")]
    {
        arke_platform::linux::os_release::describe()
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::platform::sys::windows_version()
            .map_or_else(String::new, |(a, b, c)| format!("{a}.{b} (build {c})"))
    }
}

/// The settings that differ from their defaults and a few that always count (`registry.rs`), without
/// paths, names or command lines, and what no row of Settings has.
fn settings_summary(s: &Settings) -> String {
    use std::fmt::Write as _;
    let mut out = report_summary(s);
    // Tags are made and shown from the list, not in Settings.
    if !s.tags.is_empty() {
        let (made, names) = (s.tags.len(), s.tag_names);
        let _ = writeln!(out, "- tags made {made}, their names shown {names}");
    }
    out
}

/// "Open folders in Arke" and Win+E: the settings, and who the registry says handles folders and
/// Win+E now (read only). `with_registry` is false on the UI thread (the issue URL).
fn shell_integration(s: &Settings, with_registry: bool) -> String {
    let mut out = format!(
        "- open folders in Arke {}, Win+E too {}, single window {}\n",
        s.open_folders_in_arke, s.win_e_opens_arke, s.single_window
    );
    if with_registry {
        for line in crate::platform::takeover::describe_registration() {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// The end of the log: whole lines from the previous log (what the log held before it last
/// restarted) and the current one, the newest `max_bytes` at most. Everything is scrubbed
/// afterwards like the rest of the report.
fn log_tail(previous: &str, current: &str, max_bytes: usize) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0;
    for line in current.lines().rev().chain(previous.lines().rev()) {
        bytes += line.len() + 1;
        if bytes > max_bytes {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    kept.join("\n")
}

/// The log as it is on disk: what the previous log file holds, then the current one's; `None`
/// when there is no log file to read (a debug build logs to the console). Runs on a background
/// thread.
fn read_logs() -> Option<(String, String)> {
    let current = std::fs::read_to_string(crate::crashlog::log_path()?).ok()?;
    // Missing (the log hasn't rotated yet) or unreadable: the current log alone.
    let previous = crate::crashlog::previous_log_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    Some((previous, current))
}

/// Full report text. Runs on a background thread; `with_registry` false leaves out what needs
/// reading the system (the registry, the drives, the security software, the display), as the
/// tests do. `mask_names` hides volume labels, as the scrub that follows hides file names.
/// `window` is what the UI thread knew of the window the report is about.
fn compose(
    s: &Settings,
    with_log: bool,
    with_registry: bool,
    mask_names: bool,
    window: WindowFacts,
) -> String {
    use std::fmt::Write as _;
    // The lines taken from the log (the last crash, the menus held up) go with the log itself.
    let logs = if with_log { read_logs() } else { None };
    let mut environment = environment();
    if with_registry {
        let whole = logs
            .as_ref()
            .map(|(previous, current)| format!("{previous}\n{current}"));
        environment.push_str(&diagnostics::environment_lines(
            window.shown,
            window.native,
            window.held,
            whole.as_deref(),
        ));
    }
    let mut out = format!(
        "## {}\n\n{}\n## {}\n\n{}\n## {}\n\n{}",
        t!("report.environment"),
        environment,
        t!("report.settings"),
        settings_summary(s),
        t!("report.shell"),
        shell_integration(s, with_registry)
    );
    if with_registry {
        let _ = write!(
            out,
            "\n## {}\n\n{}\n## {}\n\n{}",
            t!("report.security"),
            diagnostics::security_section(),
            t!("report.disks"),
            diagnostics::disks_section(mask_names)
        );
    }
    if with_log {
        let log = logs.map_or_else(
            || t!("report.no_log").into_owned(),
            |(previous, current)| log_tail(&previous, &current, LOG_BYTES),
        );
        let _ = write!(out, "\n## {}\n\n```\n{}\n```\n", t!("report.log"), log);
    }
    out
}

/// Where the log's lines begin in a report's `lines`: past its heading, an empty line and the
/// fence. The end when there is no log.
fn log_start(lines: &[&str]) -> usize {
    let heading = format!("## {}", t!("report.log"));
    let at = lines.iter().position(|line| *line == heading);
    at.map_or(lines.len(), |at| (at + 3).min(lines.len()))
}

/// A log line kept however old it is: a crash, or the panic before it.
fn says_crash(line: &str) -> bool {
    line.starts_with("[crash]") || line.contains("] panic (thread ")
}

/// `report` (already scrubbed) with no more than `max` characters, for the clipboard: the oldest
/// log lines go, whole, but for those that tell of a crash, with a "…" where some are missing.
/// What comes before the log stays as it is.
fn to_paste(report: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if report.chars().count() <= max {
        return report.into();
    }
    let lines: Vec<&str> = report.lines().collect();
    // With its line break.
    let size = |line: &str| line.chars().count() + 1;
    let start = log_start(&lines);
    // The closing fence, which stays.
    let end = lines[start..]
        .iter()
        .rposition(|line| *line == "```")
        .map_or(lines.len(), |at| start + at);
    let fixed: usize = lines[..start]
        .iter()
        .chain(&lines[end..])
        .map(|l| size(l))
        .sum();
    let mut room = max.saturating_sub(fixed + size(GAP));
    let mut kept = vec![false; end - start];
    // The crashes first, the newest before the others, each with the gap that may follow it.
    for (at, line) in lines[start..end].iter().enumerate().rev() {
        let needs = size(line) + size(GAP);
        if says_crash(line) && needs <= room {
            room -= needs;
            kept[at] = true;
        }
    }
    for (at, line) in lines[start..end].iter().enumerate().rev() {
        if kept[at] {
            continue;
        }
        if size(line) > room {
            break;
        }
        room -= size(line);
        kept[at] = true;
    }
    let mut out = String::with_capacity(report.len().min(max * 2));
    let mut put = |line: &str| {
        out.push_str(line);
        out.push('\n');
    };
    lines[..start].iter().for_each(|line| put(line));
    let mut in_gap = false;
    for (line, kept) in lines[start..end].iter().zip(kept) {
        if kept {
            put(line);
        } else if !in_gap {
            put(GAP);
        }
        in_gap = !kept;
    }
    lines[end..].iter().for_each(|line| put(line));
    out.into()
}

/// Everything but letters, digits and `-_.~` is escaped in a URL query value.
const QUERY_VALUE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Percent-encodes a URL query value.
fn encode(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, QUERY_VALUE).to_string()
}

/// GitHub turns away longer new-issue URLs.
const MAX_URL: usize = 7_500;

/// New-issue URL on the bug report form, filled in: version, system (the form's Windows field) and
/// build in their fields, and in Log the report itself (already scrubbed) with the log lines that
/// help most that the URL can hold (`pick_for_url`). The whole report is on the clipboard as well.
/// Reads files on Linux: background thread.
pub(super) fn issue_url(repo: &str, report: &str) -> String {
    let windows = system_version();
    let arch = if cfg!(target_arch = "aarch64") {
        "ARM64"
    } else {
        "x64"
    };
    // No title: the reporter names the problem (a prefix made every report read as a bug).
    let url = |log: &str| {
        format!(
            "https://github.com/{repo}/issues/new?template=bug_report.yml&version={}&windows={}&arch={}&log={}",
            encode(build_info::VERSION),
            encode(&windows),
            arch,
            encode(log)
        )
    };
    let whole = url(report);
    if whole.len() <= MAX_URL {
        return whole;
    }
    // What is left out is some of the log's lines (between its heading with the fence and the
    // closing fence): the ones that help stay, see `pick_for_url`.
    let lines: Vec<&str> = report.lines().collect();
    let start = log_start(&lines);
    let end = lines[start..]
        .iter()
        .rposition(|line| *line == "```")
        .map_or(lines.len(), |at| start + at);
    let (head, log, tail) = (&lines[..start], &lines[start..end], &lines[end..]);
    // Escaping is per byte, so the address grows by exactly what each line encodes to and a line
    // break (`%0A`): what is left over once the rest is in can be handed out line by line.
    let rest: Vec<&str> = head.iter().chain(tail).copied().collect();
    let room = MAX_URL.saturating_sub(url(&rest.join("\n")).len());
    let kept = pick_for_url(log, room);
    let mut text: Vec<&str> = head.to_vec();
    let mut in_gap = false;
    for (line, keep) in log.iter().zip(kept) {
        if keep {
            text.push(line);
        } else if !in_gap {
            text.push(GAP);
        }
        in_gap = !keep;
    }
    text.extend(tail);
    url(&text.join("\n"))
}

/// Marks where log lines are left out.
const GAP: &str = "…";

/// The line's level (`WARN`, `ERROR`...) in `[time LEVEL origin] message`.
fn level(line: &str) -> Option<&str> {
    line.strip_prefix('[')?
        .split_once(' ')?
        .1
        .split_whitespace()
        .next()
}

/// A log line that tells of a fault: an error or a crash.
fn says_error(line: &str) -> bool {
    says_crash(line) || level(line) == Some("ERROR")
}

/// A log line at the warning level.
fn says_warning(line: &str) -> bool {
    level(line) == Some("WARN")
}

/// Lines kept before and after the latest error, for what led to it and what followed.
const BEFORE_ERROR: usize = 4;
const AFTER_ERROR: usize = 6;

/// Which of the log's `lines` the new-issue address keeps (flags, in the lines' order) when `room`
/// bytes of it are left. First what helps: the lines around the latest error, then the crashes,
/// errors and warnings, the newest of each first; a quarter of the room is kept back for the
/// newest lines, which show what Arke was doing last. A line is kept whole or not at all, so no
/// character or escape is cut, and a mark is reserved for every place lines may be missing.
fn pick_for_url(lines: &[&str], room: usize) -> Vec<bool> {
    // What a line adds to the address: its escaped text and the escaped line break.
    let cost = |line: &str| encode(line).len() + 3;
    let gap = cost(GAP);
    let mut room = room.saturating_sub(gap);
    let newest = room / 4;
    let mut kept = vec![false; lines.len()];
    let mut keep = |at: usize, reserve: usize, room: &mut usize| {
        let needs = cost(lines[at]) + reserve;
        if !kept[at] && needs + newest <= *room {
            kept[at] = true;
            *room -= needs;
        }
    };
    let latest = lines
        .iter()
        .rposition(|line| says_error(line))
        .or_else(|| lines.iter().rposition(|line| says_warning(line)));
    if let Some(latest) = latest {
        // The error itself first, so the lines around it can't crowd it out.
        keep(latest, gap, &mut room);
        let from = latest.saturating_sub(BEFORE_ERROR);
        let to = (latest + AFTER_ERROR).min(lines.len() - 1);
        for at in (from..=to).filter(|at| *at != latest) {
            keep(at, 0, &mut room);
        }
    }
    let kinds: [fn(&str) -> bool; 3] = [says_crash, says_error, says_warning];
    for kind in kinds {
        for at in (0..lines.len()).rev().filter(|at| kind(lines[*at])) {
            keep(at, gap, &mut room);
        }
    }
    // The rest of the room: the newest lines, in a row.
    for at in (0..lines.len()).rev() {
        if kept[at] {
            continue;
        }
        let needs = cost(lines[at]);
        if needs > room {
            break;
        }
        room -= needs;
        kept[at] = true;
    }
    kept
}

/// New-issue URL on the idea form: an idea needs no version, log or settings, so nothing is filled
/// in or copied.
pub(super) fn idea_url(repo: &str) -> String {
    format!("https://github.com/{repo}/issues/new?template=feature_request.yml")
}

/// Prepares the report again in the background (card opened, an option changed, Refresh).
fn refresh_draft(cx: &mut App) {
    let mut d = draft(cx);
    d.generation += 1;
    d.loading = true;
    let (generation, with_log, mask) = (d.generation, d.include_log, d.mask_names);
    cx.set_global(d);
    // After the click that came here is handled: GPUI can't be asked about a window while it
    // handles one.
    cx.defer(move |cx| start_prepare(generation, with_log, mask, cx));
}

/// Reads the window's facts on the UI thread, then prepares the report of `generation` on a
/// background thread, unless a newer one was asked for meanwhile.
fn start_prepare(generation: u64, with_log: bool, mask: bool, cx: &mut App) {
    if draft(cx).generation != generation {
        return;
    }
    let window = WindowFacts {
        held: memory_held(cx),
        ..window_facts(cx)
    };
    let settings = SettingsStore::global(cx).read(cx).settings.clone();
    let prepared = crate::ask::on_thread("report-prepare", move || {
        prepare(&settings, with_log, mask, window)
    });
    cx.spawn(async move |cx| {
        if let Some(text) = prepared.await {
            cx.update(|cx| {
                let mut d = draft(cx);
                if d.generation == generation {
                    d.ready(text);
                    cx.set_global(d);
                }
            });
        }
    })
    .detach();
}

/// What to copy or save: the text the card shows when it is ready, plus the options to prepare
/// the same text if it isn't.
fn text_to_send(cx: &App) -> (Option<String>, bool, bool) {
    let d = draft(cx);
    (d.text.filter(|_| !d.loading), d.include_log, d.mask_names)
}

/// What a "Report a problem" button asks of the window: they use its shell and folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReportAction {
    /// Copy the report; with a repository, also open a new issue there.
    Copy(Option<&'static str>),
    /// Open the idea form in the repository (no report).
    Suggest(&'static str),
    /// Copy the support address.
    CopyEmail,
    /// Save the report to Downloads.
    Save,
}

impl Workspace {
    /// A "Report a problem" button on the Settings page.
    pub(super) fn report(&mut self, action: ReportAction, cx: &mut Context<Self>) {
        match action {
            ReportAction::Copy(repo) => self.copy_report(repo, cx),
            ReportAction::Suggest(repo) => open_url(&idea_url(repo), cx),
            ReportAction::CopyEmail => self.copy_support_email(cx),
            ReportAction::Save => self.save_report(cx),
        }
    }

    /// Copies the report to the clipboard, as long as can be pasted on GitHub ([`to_paste`]), then,
    /// with `repo`, opens a new issue there filled in with it ([`issue_url`]).
    fn copy_report(&mut self, repo: Option<&'static str>, cx: &mut Context<Self>) {
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let shell = Arc::clone(&self.active_view().read(cx).services.shell);
        let (shown, with_log, mask) = text_to_send(cx);
        let copied = crate::ask::on_thread("report-copy", move || {
            let text =
                shown.unwrap_or_else(|| prepare(&settings, with_log, mask, WindowFacts::default()));
            let text = to_paste(&text, MAX_PASTE);
            let result = shell
                .set_clipboard_text(&text)
                .map(|()| t!("report.copied").into_owned())
                .map_err(ReportError::from);
            let url = repo.map(|repo| issue_url(repo, &text));
            (result, url)
        });
        cx.spawn(async move |_, cx| {
            if let Some((result, url)) = copied.await {
                cx.update(|cx| {
                    let ok = result.is_ok();
                    cx.set_global(ReportNote(Some(result.map_err(|e| e.to_string()))));
                    if ok && let Some(url) = &url {
                        open_url(url, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Copies [`SUPPORT_EMAIL`] to the clipboard.
    fn copy_support_email(&mut self, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.active_view().read(cx).services.shell);
        let copied = crate::ask::on_thread("report-email", move || {
            shell
                .set_clipboard_text(SUPPORT_EMAIL)
                .map(|()| t!("report.email_copied").into_owned())
                .map_err(ReportError::from)
        });
        cx.spawn(async move |_, cx| {
            if let Some(result) = copied.await {
                cx.update(|cx| {
                    cx.set_global(ReportNote(Some(result.map_err(|e| e.to_string()))));
                });
            }
        })
        .detach();
    }

    /// Saves a timestamped report `.txt` to Downloads and selects it in the file list (in Arke,
    /// not File Explorer).
    fn save_report(&mut self, cx: &mut Context<Self>) {
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let explorer = self.active_view().read(cx);
        let shell = Arc::clone(&explorer.services.shell);
        let folder = explorer
            .places
            .iter()
            .find(|p| {
                matches!(
                    p.kind,
                    crate::shell::PlaceKind::Folder(crate::shell::KnownFolder::Downloads)
                )
            })
            .map(|p| p.path.clone());
        let (shown, with_log, mask) = text_to_send(cx);
        let saved =
            crate::ask::on_thread("report-save", move || -> Result<PathBuf, ReportError> {
                let folder = folder.ok_or(ReportError::NoFolder)?;
                let stamp = shell
                    .local_parts(std::time::SystemTime::now())
                    .map_or_else(String::new, |[y, m, d, h, mi, _]| {
                        format!(" {y}-{m:02}-{d:02} {h:02}{mi:02}")
                    });
                let path = folder.join(format!("{}{stamp}.txt", t!("report.file_stem")));
                let text = shown
                    .unwrap_or_else(|| prepare(&settings, with_log, mask, WindowFacts::default()));
                std::fs::write(&path, text).map_err(ReportError::Write)?;
                Ok(path)
            });
        cx.spawn(async move |this, cx| {
            if let Some(result) = saved.await {
                cx.update(|cx| {
                    // The saved report is waiting, selected, in the active tab once Settings
                    // closes; the note says where it went meanwhile.
                    if let Ok(path) = &result
                        && let (Some(dir), Some(name)) = (path.parent(), path.file_name())
                    {
                        let name = Arc::from(name.to_string_lossy().as_ref());
                        let dir = dir.to_path_buf();
                        let _ = this.update(cx, |ws, cx| {
                            ws.active_view().clone().update(cx, |v, cx| {
                                v.navigate_selecting(dir, arke_core::NavKind::New, Some(name), cx);
                            });
                        });
                    }
                    let note = result
                        .map(|path| {
                            t!("report.saved", path = path.display().to_string()).into_owned()
                        })
                        .map_err(|e| e.to_string());
                    cx.set_global(ReportNote(Some(note)));
                });
            }
        })
        .detach();
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "The card reads top to bottom: what is sent, the options, the exact text, the actions"
)]
pub(super) fn report_card(
    open: bool,
    scroll: &gpui::ScrollHandle,
    scrollbar: &crate::scrollbar::ScrollbarDrag,
    cx: &mut Context<SettingsPanel>,
) -> gpui::AnyElement {
    let repo = build_info::RELEASES_REPO;
    let note = cx.try_global::<ReportNote>().cloned().unwrap_or_default().0;
    let mut actions = div().flex().flex_wrap().gap(theme::s_8());
    if !repo.is_empty() {
        actions = actions.child(button(
            "report-github",
            t!("report.github"),
            true,
            cx.listener(move |_, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Report(ReportAction::Copy(Some(repo))));
            }),
        ));
        actions = actions.child(button(
            "report-idea",
            t!("report.github_idea"),
            false,
            cx.listener(move |_, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Report(ReportAction::Suggest(repo)));
            }),
        ));
    }
    actions = actions.child(button(
        "report-copy",
        t!("report.copy"),
        repo.is_empty(),
        cx.listener(|_, _: &gpui::ClickEvent, _, cx| {
            cx.emit(SettingsEvent::Report(ReportAction::Copy(None)));
        }),
    ));
    actions = actions.child(button(
        "report-save",
        t!("report.save"),
        false,
        cx.listener(|_, _: &gpui::ClickEvent, _, cx| {
            cx.emit(SettingsEvent::Report(ReportAction::Save));
        }),
    ));
    // Only when logging to a file (not in a debug build, which logs to the console).
    if crate::crashlog::log_path().is_some() {
        actions = actions.child(button(
            "report-log-file",
            t!("report.open_log"),
            false,
            // Settings closes and the log shows, selected, in the active tab.
            cx.listener(|_, _: &gpui::ClickEvent, _, cx| {
                if let Some(path) = crate::crashlog::log_path() {
                    cx.emit(SettingsEvent::Reveal(path.to_path_buf()));
                }
            }),
        ));
    }
    let email = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme::s_8())
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(readable(
                    t!("report.email", address = SUPPORT_EMAIL).into_owned(),
                )),
        )
        .child(button(
            "report-email-copy",
            t!("menu.copy"),
            false,
            cx.listener(|_, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Report(ReportAction::CopyEmail));
            }),
        ));
    let d = draft(cx);
    // Prepared when the card is first opened; Refresh picks up newer log lines.
    if open && d.text.is_none() && !d.loading {
        cx.defer(refresh_draft);
    }
    let options = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme::s_16())
        .child(check_row(
            "report-mask",
            t!("report.mask_names"),
            d.mask_names,
            |cx| {
                let mut d = draft(cx);
                d.mask_names = !d.mask_names;
                cx.set_global(d);
                refresh_draft(cx);
            },
        ))
        .child(check_row(
            "report-log",
            t!("report.include_log"),
            d.include_log,
            |cx| {
                let mut d = draft(cx);
                d.include_log = !d.include_log;
                cx.set_global(d);
                refresh_draft(cx);
            },
        ))
        .child(div().flex_1())
        .child(button(
            "report-refresh",
            t!("report.refresh"),
            false,
            |_, _, cx: &mut App| refresh_draft(cx),
        ));
    let preview = d
        .text
        .clone()
        .filter(|_| !d.loading)
        .unwrap_or_else(|| t!("report.preview_loading").into_owned());
    // Of a long report, the copy is shorter than what is shown and saved.
    let what = if d.length > MAX_PASTE && !d.loading {
        t!("report.what_cut")
    } else {
        t!("report.what")
    };
    let body = div()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(readable(what.into_owned())),
        )
        .children((!repo.is_empty()).then(|| {
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(readable(t!("report.paste_hint").into_owned()))
        }))
        .child(options)
        .child(crate::scrollbar::nested(
            div()
                .id("report-preview")
                .debug_selector(|| "report-preview".to_owned())
                // On the box, not on the text in it, which reaches over what is around the box
                // once it scrolls.
                .a11y_text_only(|| preview.clone())
                .max_h(crate::theme::scaled_px(280.))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .px(theme::s_12())
                .py(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::wash())
                .font_family(theme::mono_font())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(SharedString::from(preview)),
            scroll,
            Rc::clone(scrollbar),
        ))
        .child(actions)
        .child(email)
        .children(note.map(|note| {
            // As the backup's result: a failure interrupts the screen reader.
            let (icon, color, text, role) = match note {
                Ok(text) => (Icon::Check, theme::signal(), text, gpui::Role::Status),
                Err(e) => (Icon::Close, theme::danger(), e, gpui::Role::Alert),
            };
            div()
                .id("report-note")
                .a11y_live(role, text.clone())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .min_h(crate::theme::scaled_px(28.))
                .child(
                    svg()
                        .path(icon.path())
                        .size(theme::icon_sm())
                        .text_color(color),
                )
                .child(div().text_size(theme::fs_12()).child(text))
        }))
        .into_any_element();
    expander(
        "report",
        Icon::Feedback,
        t!("report.title"),
        t!("report.desc"),
        div().into_any_element(),
        open,
        body,
        cx,
    )
}

#[cfg(test)]
impl Workspace {
    /// Shows `text` as the prepared report, so a test needn't wait for the log.
    pub(crate) fn set_report_text_for_test(text: String, cx: &mut App) {
        let mut d = draft(cx);
        // Newer than any preparation still running.
        d.generation += 1;
        d.ready(text);
        cx.set_global(d);
    }
}

/// A check box with its label, like the "Remember" box in the network dialog.
pub(super) fn check_row(
    id: &'static str,
    label: std::borrow::Cow<'static, str>,
    on: bool,
    toggle: impl Fn(&mut App) + 'static,
) -> gpui::AnyElement {
    crate::components::Checkbox::new(id, label.into_owned(), on)
        .key_stop()
        .text_size(theme::fs_13())
        .on_toggle(move |_, _, cx| toggle(cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_PASTE, MAX_URL, compose, encode, installed_from, issue_url, log_tail, to_paste,
    };
    use crate::update::PackageManager;

    #[test]
    fn a_report_names_where_arke_was_installed_from() {
        assert_eq!(installed_from(Some(PackageManager::Aur)), "AUR");
        assert_eq!(installed_from(Some(PackageManager::Apt)), "APT");
        assert_eq!(installed_from(None), "Arke's download (updates itself)");
    }

    #[test]
    fn issue_urls_are_encoded_and_short_enough() {
        // Multi-byte UTF-8 is percent-encoded byte by byte.
        assert_eq!(encode("a b/中"), "a%20b%2F%E4%B8%AD");
        let report = compose(
            &crate::settings::Settings::default(),
            false,
            false,
            true,
            super::WindowFacts::default(),
        );
        assert!(
            report.contains(", start Home, "),
            "the start location (#116)"
        );
        assert!(
            report.contains(", folder-views true, "),
            "whether folders remember their views (#124)"
        );
        assert!(
            report.contains("\n- Installed from: "),
            "where Arke came from"
        );
        let url = issue_url("me/arke-releases", &report);
        assert!(
            url.starts_with(
                "https://github.com/me/arke-releases/issues/new?template=bug_report.yml&version="
            ),
            "the bug form, with no title: {url}"
        );
        assert_eq!(
            super::idea_url("me/arke-releases"),
            "https://github.com/me/arke-releases/issues/new?template=feature_request.yml",
            "an idea carries no report"
        );
        assert!(url.contains(&format!("&version={}", encode(crate::build_info::VERSION))));
        assert!(url.contains("&arch=x64") || url.contains("&arch=ARM64"));
        assert!(
            url.contains(&format!("&log={}", &encode(&report)[..40])),
            "the report goes in Log"
        );
        assert!(!url.contains(' '));
    }

    /// No path, name, address or command line of the user's comes out of the settings, even before
    /// the report is scrubbed: only that they were changed.
    #[test]
    fn the_settings_say_nothing_private() {
        use crate::settings::{NewTabAction, Settings, StartLocation};
        let folder = std::path::PathBuf::from(r"C:\Users\Mallory\Secret plan");
        let command = r#""C:\Users\Mallory\Secret plan\tool.exe" --as Mallory "%1""#;
        let s = Settings {
            pinned: vec![folder.clone()],
            favorites: Some(vec![folder.clone()]),
            background_image: Some(folder.join("Mallory.jpg")),
            font: "Mallory's hand".to_owned(),
            start_location: StartLocation::Folder,
            start_folder: Some(folder.clone()),
            start_workspace: Some("Secret plan".to_owned()),
            new_tab: NewTabAction::Folder,
            new_tab_folder: Some(folder.clone()),
            external_preview: command.to_owned(),
            external_preview_switch: command.to_owned(),
            external_copy: command.to_owned(),
            search_network: vec![folder.clone()],
            search_excluded: vec![folder],
            column_order: vec!["Mallory".to_owned()],
            commands: vec![crate::custom_commands::CustomCommand {
                name: "Secret plan".to_owned(),
                run: command.to_owned(),
                ..Default::default()
            }],
            tags: vec![arke_core::tags::Tag {
                id: arke_core::tags::TagId(1),
                name: "Mallory".to_owned(),
                color: arke_core::tags::TagColor::default(),
            }],
            ..Settings::default()
        };
        let said = super::settings_summary(&s);
        for private in ["Mallory", "Secret", "Users", "tool.exe", "--as", "\\"] {
            assert!(!said.contains(private), "{private}: {said}");
        }
        for key in [
            "background",
            "font",
            "external-preview",
            "external-preview-switch",
            "external-copy",
            "search-drives",
            "search-net-places",
            "own-commands",
        ] {
            assert!(
                said.contains(&format!("{key} (value left out)")),
                "{key}: {said}"
            );
        }
        assert!(said.contains(", new-tab Folder"), "{said}");
        assert!(said.contains("\n- tags made 1, "), "{said}");
    }

    /// A log that just restarted still has its earlier lines in the report: the previous log's
    /// newest lines come before the current log's, and only whole lines are kept.
    #[test]
    fn the_log_tail_continues_into_the_previous_log() {
        let previous = "p1\np2\np3\n";
        let current = "c1\nc2\n";
        assert_eq!(log_tail(previous, current, 1000), "p1\np2\np3\nc1\nc2");
        // Room for three lines of three bytes: the newest ones, none cut in half.
        assert_eq!(log_tail(previous, current, 11), "p3\nc1\nc2");
        assert_eq!(log_tail("", current, 1000), "c1\nc2");
        assert_eq!(log_tail(previous, "", 1000), "p1\np2\np3");
    }

    /// A log tail far longer than a URL still comes out with its newest lines and fast.
    #[test]
    fn a_very_long_log_still_fits_the_url() {
        let lines: Vec<String> = (0..3000)
            .map(|i| format!("[2026-11-16T00:00:00Z INFO  arke] line number {i} with some words"))
            .collect();
        let report = format!(
            "## Environment\n\n- Arke: x\n\n## {}\n\n```\n{}\n```\n",
            t!("report.log"),
            lines.join("\n")
        );
        let url = issue_url("me/arke", &report);
        assert!(url.len() <= MAX_URL, "{}", url.len());
        assert!(url.contains(&encode("line number 2999 ")));
    }

    fn report_of(log: &[String]) -> String {
        format!(
            "## Environment\n\n- Arke: x\n\n## {}\n\n```\n{}\n```\n",
            t!("report.log"),
            log.join("\n")
        )
    }

    /// What is copied fits a GitHub issue (#1584): counted in characters, not bytes, whole lines
    /// cut from the oldest on, the sections before the log and any crash kept.
    #[test]
    fn a_copied_report_fits_a_github_issue() {
        let mut lines: Vec<String> = (0..3000)
            .map(|i| format!(r"[2026-12-15T00:00:00Z INFO  arke] 第 {i} 行 C:\使用者\文件\報告"))
            .collect();
        lines[40] = "[crash] exception 0xC0000005 at 0x1 in module arke.exe+0x1".into();
        lines[41] = "[crash] called from arke.exe+0x2".into();
        let report = report_of(&lines);
        let copied = to_paste(&report, MAX_PASTE);
        let length = copied.chars().count();
        assert!(length <= MAX_PASTE, "{length}");
        // Filled up to a line's length, though it is more bytes than that.
        assert!(
            length > MAX_PASTE - 60 && copied.len() > MAX_PASTE,
            "{length}"
        );
        let log = format!("```\n…\n{}\n{}\n…\n[2026", lines[40], lines[41]);
        assert!(copied.contains(&log), "{}", &copied[..400]);
        assert!(copied.starts_with("## Environment\n\n- Arke: x\n\n"));
        assert!(copied.ends_with(&format!("{}\n```\n", lines[2999])));
        let whole = copied.lines().filter(|l| l.starts_with("[2026"));
        assert!(
            whole
                .into_iter()
                .all(|l| lines.iter().any(|line| line == l))
        );

        // One that fits is copied as it is shown and saved.
        let short = report_of(&lines[..100]);
        assert_eq!(to_paste(&short, MAX_PASTE), short);
    }

    /// Crashes over and over don't make it too long either: the newest of them stay.
    #[test]
    fn many_crashes_are_cut_too() {
        let lines: Vec<String> = (0..2000)
            .map(|i| format!("[crash] exception {i} in module arke.exe, called from far away"))
            .collect();
        let copied = to_paste(&report_of(&lines), MAX_PASTE).into_owned();
        assert!(copied.chars().count() <= MAX_PASTE);
        assert!(copied.contains("exception 1999 ") && !copied.contains("exception 0 "));
    }

    /// The comment that tells an issue its fix is out asks, for the ones it doesn't fix for the
    /// reporter, for a new problem report from the new version (what the report says about the PC
    /// has grown since), and keeps the markers the workflow finds its earlier comments by.
    #[test]
    fn the_release_notice_asks_for_a_new_report() {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.github/release-notice.sh");
        let script = std::fs::read_to_string(script).unwrap();
        // The preview's, the stable release's and the one that asks to try it.
        let comments: Vec<&str> = script
            .lines()
            .filter(|line| line.starts_with("  text=") || line.starts_with("  ask="))
            .collect();
        assert_eq!(comments.len(), 3, "{comments:?}");
        for line in comments {
            assert!(
                line.contains("new problem report") && line.contains("Report a problem"),
                "{line}"
            );
        }
        for marker in [
            "<!-- release-notice:preview -->",
            "<!-- release-notice:stable -->",
        ] {
            assert!(script.contains(marker), "{marker}");
        }
    }

    /// The form on GitHub gets only some of the log, so the page and the form both say where the
    /// complete report is and how to bring it in: on the clipboard, Ctrl+V in the Log box; too long
    /// for that, the saved file dragged in. In every language the page has.
    #[test]
    fn the_page_and_the_form_say_how_to_bring_in_the_whole_report() {
        for locale in arke_lang::codes() {
            let text = t!("report.paste_hint", locale = locale);
            assert!(text != "report.paste_hint", "{locale}: not translated");
            assert!(text.contains("+V"), "{locale}: {text}");
        }
        let form = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.github/ISSUE_TEMPLATE/bug_report.yml");
        let form = std::fs::read_to_string(form).unwrap();
        assert!(
            form.contains("Ctrl+V") && form.contains("drag"),
            "the form's Log field"
        );
    }

    /// What the address holds is what helps: the warnings and errors, a crash, the lines around
    /// the latest error, then the newest lines; in time order, with a mark where lines are left
    /// out. Start-up chatter of a long log doesn't push them out.
    #[test]
    fn the_url_keeps_errors_and_what_surrounds_the_latest_one() {
        let mut lines: Vec<String> = (0..3000)
            .map(|i| format!("[2026-12-15T00:00:00.000+08:00 INFO  arke] line number {i} 中"))
            .collect();
        lines[10] = "[2026-12-15T00:00:00.000+08:00 WARN  arke] early warning".into();
        lines[40] = "[crash] exception 0xC0000005 at 0x1 in module x.dll+0x1 (thread main)".into();
        lines[1500] = "[2026-12-15T00:00:00.000+08:00 ERROR arke] the latest error".into();
        let report = report_of(&lines);
        let url = issue_url("me/arke", &report);
        assert!(url.len() <= MAX_URL, "{}", url.len());
        let at = |text: &str| url.find(&encode(text));
        let (warn, crash, error) = (
            at("early warning").expect("the warning"),
            at("in module x.dll").expect("the crash"),
            at("the latest error").expect("the error"),
        );
        assert!(warn < crash && crash < error, "time order");
        assert!(at("line number 1498 ").is_some(), "before the error");
        assert!(at("line number 1503 ").is_some(), "after the error");
        let newest = at("line number 2999 ").expect("the newest line");
        assert!(error < newest, "time order");
        assert!(
            url.contains(&encode("…\n")),
            "a mark where lines are left out"
        );
        assert!(
            at("line number 700 ").is_none(),
            "no chatter far from anything"
        );
        // Whole characters, whole escapes: it decodes back to the text it was made from.
        let log = url.split("&log=").nth(1).unwrap();
        assert!(
            percent_encoding::percent_decode_str(log)
                .decode_utf8()
                .is_ok()
        );
    }

    /// A long log is cut from the oldest lines: the report's sections and the newest lines stay.
    #[test]
    fn a_long_log_keeps_its_newest_lines() {
        let lines: Vec<String> = (0..400)
            .map(|i| format!("[2026-11-16T00:00:00Z INFO  arke] line number {i} with some words"))
            .collect();
        let report = format!(
            "## Environment\n\n- Arke: x\n\n## {}\n\n```\n{}\n```\n",
            t!("report.log"),
            lines.join("\n")
        );
        let url = issue_url("me/arke", &report);
        assert!(url.len() <= MAX_URL, "{}", url.len());
        assert!(
            url.contains(&encode("line number 399 ")),
            "newest line kept"
        );
        assert!(
            !url.contains(&encode("line number 0 ")),
            "oldest line dropped"
        );
        assert!(url.contains(&encode("## Environment")), "sections kept");
    }
}
