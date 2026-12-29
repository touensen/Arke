// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Log file and crash records at `%LOCALAPPDATA%\Arke\arke.log`.
//!
//! Release builds have no console, so logs go to a file written by a background
//! thread; once it exceeds 512 KB it becomes `arke.old.log` (replacing the one before) and a new
//! file starts, so a report still has what came just before. Panics are logged with the
//! thread name. Hard crashes (usually an access violation in a third-party DLL)
//! log the exception code, address and faulting module, then go on to Windows
//! as usual; no recovery is attempted.
//!
//! Before a panic or a hard crash ends the process, the writer thread gets a moment to write
//! what is still queued: the process used to end with the last lines (the panic itself among
//! them) still in the queue, and a report showed Arke vanish without a trace (#363).
//!
//! Debug builds log to stderr. `ARKE_LOG_STDERR` forces stderr in release too.

use arke_core::scrub::{Identity, scrub};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
const MAX_LOG: u64 = 512 * 1024;

/// Set in the child process of the log file test.
const TEST_CHILD: &str = "ARKE_TEST_LOG_CHILD";

/// The writer thread's name; it never waits for itself.
const WRITER: &str = "log";

/// How long a panic waits for the queued lines to be written.
const PANIC_FLUSH: Duration = Duration::from_millis(500);
/// The same for a hard crash, where the process may be too broken to wait long.
const CRASH_FLUSH: Duration = Duration::from_millis(200);

/// What the writer thread receives.
enum Message {
    /// Text to append.
    Line(Vec<u8>),
    /// Answer once everything before this is written.
    Flush(flume::Sender<()>),
}

/// The writer thread's queue, for [`flush`].
static QUEUE: OnceLock<flume::Sender<Message>> = OnceLock::new();

/// Forwards log output to the writer thread.
struct Lines(flume::Sender<Message>);

impl Write for Lines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !is_noise(buf) {
            let _ = self.0.send(Message::Line(buf.to_vec()));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// GPUI errors that only mean a window closed a moment before GPUI got to it: every menu (a
/// window of its own) that closes logs one. They aren't problems, but as ERROR lines they fill
/// the log and every problem report with what reads like a fault.
fn is_noise(line: &[u8]) -> bool {
    const NOISE: [&str; 2] = [
        "] scheduling follow-up frame for window ",
        "] handling active status change for window ",
    ];
    let Ok(line) = std::str::from_utf8(line) else {
        return false;
    };
    line.trim_end().ends_with(": window not found") && NOISE.iter().any(|n| line.contains(n))
}

/// Where a record comes from: its target, or, when the target is empty, the source file and line.
/// GPUI's `log_err` names the target from a `crates/` folder in the caller's path, which the
/// vendored and registry copies of GPUI don't have, so its lines had no origin at all (#909).
fn origin(target: &str, file: Option<&str>, line: Option<u32>) -> String {
    if !target.is_empty() {
        return target.to_owned();
    }
    let Some(file) = file else {
        return String::new();
    };
    let file = file.replace('\\', "/");
    // `C:/x/gpui-pre-windows-0.3.14/src/window.rs` -> `gpui-pre-windows-0.3.14/src/window.rs`.
    let short = file.rsplit_once("/src/").map_or_else(
        || file.clone(),
        |(head, tail)| format!("{}/src/{tail}", head.rsplit('/').next().unwrap_or(head)),
    );
    line.map_or_else(|| short.clone(), |line| format!("{short}:{line}"))
}

/// One log line in `env_logger`'s own layout (`[time LEVEL origin] message`), with [`origin`].
fn format_line(
    time: impl std::fmt::Display,
    level: log::Level,
    target: &str,
    file: Option<&str>,
    line: Option<u32>,
    args: std::fmt::Arguments<'_>,
) -> String {
    format!("[{time} {level:<5} {}] {args}", origin(target, file, line))
}

/// A log line's time: the PC's own clock with the offset from UTC written out
/// (`2026-12-08T13:24:55.123+08:00`). Times in UTC read as if nothing had been logged lately (#34).
fn log_time(now: SystemTime, utc_offset: i64) -> String {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let local = i64::try_from(since.as_secs()).unwrap_or(0) + utc_offset;
    let (year, month, day) = arke_core::time::civil_from_days(local.div_euclid(86_400));
    let secs = local.rem_euclid(86_400);
    let sign = if utc_offset < 0 { '-' } else { '+' };
    let offset = utc_offset.abs() / 60;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}{sign}{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        since.subsec_millis(),
        offset / 60,
        offset % 60,
    )
}

/// Path of the log file, or `None` when logging to the console.
pub(crate) fn log_path() -> Option<&'static std::path::Path> {
    LOG_PATH.get().map(PathBuf::as_path)
}

/// The previous log file next to `log` (`arke.log` -> `arke.old.log`): what the log held before
/// it passed its size limit.
fn previous_of(log: &Path) -> PathBuf {
    log.with_file_name("arke.old.log")
}

/// The previous log file, or `None` when logging to the console. A report takes lines from it
/// too, so what happened before the log last restarted is still there.
pub(crate) fn previous_log_path() -> Option<PathBuf> {
    log_path().map(previous_of)
}

/// The log file being appended to. Once it holds `max` bytes it becomes the previous log (the
/// one before that is dropped) and a new file starts, so the two files together hold the last
/// `max` to `2 * max` bytes of log and never more. Nothing is cut: the file used to restart empty
/// at the next launch past the limit, and a report made soon after had little to show.
struct Rotating {
    path: PathBuf,
    file: std::fs::File,
    /// Bytes in `file`.
    size: u64,
    max: u64,
}

impl Rotating {
    /// Opens `path` for appending; a file already past `max` is moved to the previous log first.
    fn open(path: &Path, max: u64) -> std::io::Result<Self> {
        let mut size = std::fs::metadata(path).map_or(0, |m| m.len());
        if size >= max && rotate(path).is_ok() {
            size = 0;
        }
        let file = append(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            size,
            max,
        })
    }
}

impl Write for Rotating {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.size >= self.max {
            // Whatever happens, the next try is a full `max` of writes away.
            self.size = 0;
            if rotate(&self.path).is_ok()
                && let Ok(file) = append(&self.path)
            {
                self.file = file;
            }
        }
        let written = self.file.write(buf)?;
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Opens the log for appending, creating it.
fn append(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// Moves the log to the previous log's name, replacing it.
fn rotate(path: &Path) -> std::io::Result<()> {
    let previous = previous_of(path);
    // Renaming over a file fails on Windows when the target exists.
    match std::fs::remove_file(&previous) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    std::fs::rename(path, previous)
}

/// Who the log must not name.
fn who() -> &'static Identity {
    static WHO: OnceLock<Identity> = OnceLock::new();
    WHO.get_or_init(Identity::from_env)
}

/// `text` as it is written to the log file: paths and names of the user's files, accounts and
/// servers hidden (#2027), so the file never holds what a problem report would have to remove.
/// The one place text enters the file; every line goes through it on the writer thread.
fn scrubbed(text: &[u8], who: &Identity) -> String {
    scrub(&String::from_utf8_lossy(text), who, true)
}

/// Writes every message to `out` until the queue closes, answering each flush once what came
/// before it is written. What is queued when the thread wakes goes out in one write.
fn write_all(rx: &flume::Receiver<Message>, out: &mut impl Write, who: &Identity) {
    let mut batch = String::new();
    while let Ok(first) = rx.recv() {
        // Only what is queued now: lines logged while writing wait for the next round.
        let queued = rx.len();
        let mut answers = Vec::new();
        for message in std::iter::once(first).chain(rx.try_iter().take(queued)) {
            match message {
                Message::Line(chunk) => batch.push_str(&scrubbed(&chunk, who)),
                Message::Flush(done) => answers.push(done),
            }
        }
        let _ = out.write_all(batch.as_bytes());
        batch.clear();
        if !answers.is_empty() {
            let _ = out.flush();
            for done in answers {
                let _ = done.send(());
            }
        }
    }
}

/// Waits up to `wait` for the lines queued so far to reach `queue`'s writer; `false` when it
/// didn't answer in time (or there is none).
fn flush_queue(queue: &flume::Sender<Message>, wait: Duration) -> bool {
    if std::thread::current().name() == Some(WRITER) {
        return false;
    }
    let (done, answered) = flume::bounded(1);
    queue.send(Message::Flush(done)).is_ok() && answered.recv_timeout(wait).is_ok()
}

/// Waits up to `wait` for the lines logged so far to be in the log file.
pub(crate) fn flush(wait: Duration) -> bool {
    QUEUE.get().is_some_and(|queue| flush_queue(queue, wait))
}

pub(crate) fn init() {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    builder.format(|buf, record| {
        let line = format_line(
            log_time(SystemTime::now(), crate::platform::sys::clock().utc_offset),
            record.level(),
            record.target(),
            record.file(),
            record.line(),
            *record.args(),
        );
        writeln!(buf, "{line}")
    });
    // The PDF parser logs every oddity of the files a content search reads.
    if std::env::var_os("RUST_LOG").is_none() {
        builder.filter_module("lopdf", log::LevelFilter::Off);
        // The session bus client logs each connection's handshake (Linux).
        builder.filter_module("zbus", log::LevelFilter::Warn);
    }
    // Tests check the file path in a child process of their own.
    let release = !cfg!(debug_assertions) || (cfg!(test) && std::env::var_os(TEST_CHILD).is_some());
    let to_file = release && std::env::var_os("ARKE_LOG_STDERR").is_none();
    let path = crate::paths::log_file();
    if to_file && let Some(path) = path {
        let dir = path
            .parent()
            .map_or_else(PathBuf::new, std::path::Path::to_path_buf);
        let (tx, rx) = flume::unbounded::<Message>();
        let target = path.clone();
        let spawned = std::thread::Builder::new()
            .name(WRITER.into())
            .spawn(move || {
                let _ = std::fs::create_dir_all(&dir);
                let Ok(mut file) = Rotating::open(&target, MAX_LOG) else {
                    return;
                };
                write_all(&rx, &mut file, who());
            });
        if spawned.is_ok() {
            let _ = LOG_PATH.set(path);
            let _ = QUEUE.set(tx.clone());
            builder.target(env_logger::Target::Pipe(Box::new(Lines(tx))));
        }
    }
    // In a browser the console already has the log.
    if cfg!(target_family = "wasm") {
        return;
    }
    builder.init();
    log::info!(
        "main started ({} {})",
        crate::build_info::VERSION,
        std::env::current_exe().map_or_default(|p| p.display().to_string())
    );

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(
            "panic (thread {}): {info}",
            std::thread::current().name().unwrap_or("?")
        );
        // A panic on the UI thread, or in a callback that can't unwind, ends the process next:
        // what changed of the session is saved first. Skipped by a panic in that save itself,
        // which holds the lock.
        let saving = ON_PANIC.try_lock();
        if let Some(save) = saving.as_deref().and_then(Option::as_ref) {
            save();
        }
        drop(saving);
        flush(PANIC_FLUSH);
        default_hook(info);
    }));
    install_crash_filter();
}

/// What a panic saves before the process ends ([`on_panic`]).
static ON_PANIC: parking_lot::Mutex<Option<Box<dyn Fn() + Send>>> = parking_lot::Mutex::new(None);

/// Sets what a panic saves before the process may end (the session, `session_state.rs`); a later
/// call replaces it. Runs on the panicking thread, so it must not wait for a lock that thread may
/// hold.
pub(crate) fn on_panic(save: impl Fn() + Send + 'static) {
    *ON_PANIC.lock() = Some(Box::new(save));
}

/// Last-chance crash handler: log one line and let the system go on ending the process.
fn install_crash_filter() {
    crate::platform::sys::on_crash(log_crash);
}

/// Callers of the crashing function written to the log: enough to see which of Arke's own code
/// led there, through library and system frames.
const CRASH_FRAMES: usize = 32;

/// Writes what [`crate::platform::sys::on_crash`] reports, after what led up to it.
fn log_crash(crash: &crate::platform::sys::Crash<'_>) {
    // What led up to it, before the crash line.
    flush(CRASH_FLUSH);
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let _ = writeln!(file, "{}", scrubbed(crash_line(crash).as_bytes(), who()));
    // On its own line, after the crash line is in the file: walking a damaged stack can fault.
    let stack = crash.stack(CRASH_FRAMES);
    if !stack.is_empty() {
        let line = format!("[crash] called from {}", stack.join(" < "));
        let _ = writeln!(file, "{}", scrubbed(line.as_bytes(), who()));
    }
}

/// `[crash] exception 0x… at 0x… in module …+0x… (thread …)`, with what an access violation
/// touched (#1356: a wild address there means data was already corrupted).
fn crash_line(crash: &crate::platform::sys::Crash<'_>) -> String {
    use std::fmt::Write as _;
    let mut line = format!(
        "[crash] exception 0x{:08X} at 0x{:X} in module {} (thread {})",
        crash.code,
        crash.address,
        crash.module,
        std::thread::current().name().unwrap_or("?")
    );
    if let Some((kind, target)) = crash.access {
        let _ = write!(line, ", {kind} of 0x{target:X}");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flush answers only once every line before it is written, so a panic's line and what led
    /// up to it are in the file before the process ends (#363).
    #[test]
    fn a_flush_waits_for_the_lines_before_it() {
        let (tx, rx) = flume::unbounded::<Message>();
        let written = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
        let sink = std::sync::Arc::clone(&written);
        let writer = std::thread::Builder::new()
            .name(WRITER.into())
            .spawn(move || {
                struct Slow(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);
                impl Write for Slow {
                    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                        std::thread::sleep(Duration::from_millis(5));
                        self.0.lock().extend_from_slice(buf);
                        Ok(buf.len())
                    }
                    fn flush(&mut self) -> std::io::Result<()> {
                        Ok(())
                    }
                }
                write_all(&rx, &mut Slow(sink), &Identity::default());
            })
            .unwrap();
        let mut lines = Lines(tx.clone());
        for i in 0..20 {
            writeln!(lines, "line {i}").unwrap();
        }
        writeln!(lines, "panic (thread main): boom").unwrap();
        assert!(flush_queue(&tx, Duration::from_secs(5)));
        let text = String::from_utf8(written.lock().clone()).unwrap();
        assert!(text.starts_with("line 0\n"));
        assert!(text.ends_with("panic (thread main): boom\n"), "{text}");
        drop((lines, tx));
        writer.join().unwrap();
    }

    /// The file never holds a path of the user's: the writer hides the profile folder and the
    /// names below it before anything is written (#2027), and lines queued together are one write.
    #[test]
    fn the_writer_scrubs_paths_before_they_reach_the_file() {
        let who = Identity {
            profile: Some(r"C:\Users\alice".into()),
            user: Some("alice".into()),
            computer: None,
        };
        let (tx, rx) = flume::unbounded::<Message>();
        let mut lines = Lines(tx.clone());
        writeln!(
            lines,
            r"[t INFO  x] listed 3 entries (0 hidden): enumerate 0.2 ms, sort 0.0 ms, C:\Users\alice\Documents\Taxes 2025"
        )
        .unwrap();
        writeln!(lines, r"[t INFO  x] opened D:\data\plan.docx").unwrap();
        let (done, answered) = flume::bounded(1);
        tx.send(Message::Flush(done)).unwrap();
        drop((lines, tx));
        let mut out = Vec::<u8>::new();
        write_all(&rx, &mut out, &who);
        assert!(answered.try_recv().is_ok());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(r"%USERPROFILE%\Documents\***"), "{text}");
        assert!(text.contains(r"opened D:\***\***.docx"), "{text}");
        assert!(!text.contains("alice") && !text.contains("Taxes"), "{text}");
    }

    /// A record with no target (GPUI's `log_err` outside a `crates/` folder) says where it was
    /// logged from instead of leaving the origin empty (#909).
    #[test]
    fn a_record_without_a_target_names_its_source_file_and_line() {
        let line = format_line(
            "T",
            log::Level::Error,
            "",
            Some(r"C:\Users\x\.cargo\registry\src\index-abc\gpui-pre-windows-0.3.14\src\window.rs"),
            Some(846),
            format_args!("invalid window handle"),
        );
        assert_eq!(
            line,
            "[T ERROR gpui-pre-windows-0.3.14/src/window.rs:846] invalid window handle"
        );
        let vendored = origin(
            "",
            Some("third_party/gpui-pre-windows/src/util.rs"),
            Some(7),
        );
        assert_eq!(vendored, "gpui-pre-windows/src/util.rs:7");
        assert_eq!(origin("", None, Some(1)), "");
    }

    /// A record with a target keeps it, in `env_logger`'s own layout.
    #[test]
    fn a_record_with_a_target_keeps_it() {
        let line = format_line(
            "T",
            log::Level::Warn,
            "arke::explorer",
            Some("crates/app/src/explorer.rs"),
            Some(1),
            format_args!("x"),
        );
        assert_eq!(line, "[T WARN  arke::explorer] x");
    }

    /// The child of the test below: logs, then panics where unwinding is impossible, which ends
    /// the process at once, like a panic in a window procedure.
    #[test]
    #[ignore = "started by a_panic_that_ends_the_process_leaves_its_lines_in_the_file"]
    fn child_ends_with_a_panic_in_a_callback() {
        extern "C" fn callback() {
            panic!("boom in a callback");
        }
        if std::env::var_os(TEST_CHILD).is_none() {
            return;
        }
        init();
        for i in 0..2000 {
            log::info!("before the panic {i}");
        }
        callback();
    }

    #[test]
    fn a_panic_that_ends_the_process_leaves_its_lines_in_the_file() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "crashlog::tests::child_ends_with_a_panic_in_a_callback",
                "--ignored",
                "--nocapture",
            ])
            // The local folder's root: the log goes in Arke's folder under it.
            .env(if cfg!(windows) { "LOCALAPPDATA" } else { "XDG_STATE_HOME" }, &dir)
            .env(TEST_CHILD, "1")
            .env_remove("ARKE_LOG_STDERR")
            .env_remove("RUST_LOG")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        let text = std::fs::read_to_string(dir.join(crate::paths::APP_DIR).join("arke.log"))
            .unwrap_or_default();
        assert!(!status.success(), "the child should end with the panic");
        assert!(
            text.contains("before the panic 1999"),
            "lines before the panic are lost"
        );
        assert!(
            text.contains("panic (thread ") && text.contains("boom in a callback"),
            "the panic line is lost"
        );
    }

    /// A log that passes its limit while Arke runs becomes the previous log, and the new one holds
    /// what follows; the two together keep the latest lines, and the one before them goes.
    #[test]
    fn a_log_past_its_limit_becomes_the_previous_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("arke.log");
        let mut log = Rotating::open(&path, 100).unwrap();
        for i in 0..40 {
            // One write per line, like the writer thread's.
            log.write_all(format!("line {i:02} .......\n").as_bytes())
                .unwrap();
        }
        let current = std::fs::read_to_string(&path).unwrap();
        let previous = std::fs::read_to_string(previous_of(&path)).unwrap();
        assert!(current.contains("line 39"), "{current}");
        assert!(!previous.is_empty() && previous.len() < 200, "{previous}");
        // Contiguous: the previous log ends where the current one starts.
        let last_before: u32 = previous.lines().last().unwrap()[5..7].parse().unwrap();
        let first_after: u32 = current.lines().next().unwrap()[5..7].parse().unwrap();
        assert_eq!(last_before + 1, first_after);
        assert!(current.len() < 200, "{current}");
    }

    /// A log already past the limit at launch is kept as the previous log, not emptied: a report
    /// made right after a restart still has what led up to the problem.
    #[test]
    fn a_log_past_its_limit_at_launch_is_kept_as_the_previous_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("arke.log");
        std::fs::write(&path, "x".repeat(300)).unwrap();
        std::fs::write(previous_of(&path), "older").unwrap();
        let mut log = Rotating::open(&path, 100).unwrap();
        log.write_all(b"new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(
            std::fs::read_to_string(previous_of(&path)).unwrap(),
            "x".repeat(300)
        );
    }

    /// A log under the limit is appended to, as before.
    #[test]
    fn a_log_under_its_limit_is_appended_to() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("arke.log");
        std::fs::write(&path, "kept\n").unwrap();
        let mut log = Rotating::open(&path, 100).unwrap();
        log.write_all(b"new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept\nnew\n");
        assert!(!previous_of(&path).exists());
    }

    #[test]
    fn a_flush_gives_up_when_nothing_writes() {
        let (tx, rx) = flume::unbounded::<Message>();
        assert!(!flush_queue(&tx, Duration::from_millis(20)));
        drop(rx);
        assert!(!flush_queue(&tx, Duration::from_millis(20)));
    }

    /// The PC's clock and its offset, whichever side of UTC it is on and across midnight.
    #[test]
    fn log_times_are_local_with_the_offset() {
        // 2026-12-08T20:24:55.123Z.
        let now = UNIX_EPOCH + Duration::from_millis(1_796_761_495_123);
        assert_eq!(log_time(now, 0), "2026-12-08T20:24:55.123+00:00");
        assert_eq!(log_time(now, 8 * 3600), "2026-12-09T04:24:55.123+08:00");
        assert_eq!(log_time(now, -12_600), "2026-12-08T16:54:55.123-03:30");
    }

    #[test]
    fn closed_window_races_are_left_out_of_the_log() {
        assert!(is_noise(
            b"[2026-11-20T01:41:56.835Z ERROR] scheduling follow-up frame for window WindowId(2v1): window not found
"
        ));
        assert!(is_noise(
            b"[2026-11-20T01:41:56.835Z ERROR] handling active status change for window WindowId(2v3): window not found
"
        ));
        // Anything else about a window stays, and so do other errors.
        assert!(!is_noise(
            b"[2026-11-20T01:41:56.835Z ERROR] drawing and presenting frame for window WindowId(1v1): device lost
"
        ));
        assert!(!is_noise(
            b"[2026-11-20T02:05:01.969Z ERROR] scheduling follow-up frame for window WindowId(1v1): out of memory
"
        ));
    }
}
