// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Continue as administrator" on Linux (#586): Arke's side of running an operation as root.
//! The system's permission prompt is polkit's: Arke starts its own program as the helper
//! (`arke_platform::linux::admin`, which checks and runs the request) through `pkexec`, whose
//! authentication agent (GNOME Shell's, KDE's, ...) asks for an administrator's password.
//!
//! - The packages install a polkit action for the helper ([`print_policy`], `bundle.sh`): the
//!   prompt says why in the user's language, and the session keeps the permission a few minutes
//!   (`auth_admin_keep`). A copy installed in the home folder has none: `pkexec` asks with its own
//!   words, every time.
//! - A "no", a prompt closed (`pkexec` ends with 126, or 127 "Not authorized") changes nothing:
//!   the progress says so (`refused`) and the card or the dialog asks again, as after a "no" to
//!   Windows' UAC. No `pkexec`, or no agent to ask with, is a failure like any other
//!   ([`ShellError::NoAdminPrompt`]): nothing is left waiting.
//! - A delete to the trash isn't run as root: root's trash isn't the user's, and an item put in
//!   the user's trash by root couldn't be restored or emptied without root again. Its items come
//!   back as having no trash, so Arke asks about deleting them for good, as GNOME Files does in
//!   `admin://`; that delete, refused in turn, asks for permission on its own card.

use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use arke_core::failure::FailReason;
use arke_platform::linux::admin::{self, FromHelper, ToHelper};
use arke_platform::linux::mounts;
use parking_lot::Mutex;
use rust_i18n::t;

use crate::shell::{FileOp, ItemFailure, OpOutcome, OpProgress, SettledOp, ShellError};

/// `arke --polkit-policy`: prints the polkit action the packages install
/// (`/usr/share/polkit-1/actions/io.github.koimsurai.Arke.policy`), in every language Arke has.
pub(super) const POLICY_ARG: &str = "--polkit-policy";

/// Where `pkexec` is: the system's own, never one found on the `PATH`. NixOS keeps its setuid
/// copy in `/run/wrappers`.
const PKEXEC: [&str; 3] = ["/usr/bin/pkexec", "/bin/pkexec", "/run/wrappers/bin/pkexec"];
/// How often the wait for the helper looks at a cancel.
const POLL: Duration = Duration::from_millis(100);
/// The most of `pkexec`'s and the helper's error output kept, for telling why it ended.
const ERRORS_KEPT: usize = 16 * 1024;
/// How long a cancelled helper has to stop before Arke stops waiting for it. It stops before
/// its next item, but an item can hang (a share mounted inside a folder that stopped answering)
/// and the user can't stop a process of root's.
const ABANDON_AFTER: Duration = Duration::from_secs(30);

fn pkexec() -> Option<&'static Path> {
    PKEXEC.iter().map(Path::new).find(|p| p.is_file())
}

/// Arke's program, for `pkexec` to run as root: `None` when someone other than root and the
/// user could change it, or a folder above it ([`admin::trusted_program`]), since they would
/// then run what they like as root the next time the user says yes. Also `None` once it was
/// replaced on disk (an update while Arke runs): the new one is another version.
fn program() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    if admin::trusted_program(&program, admin::current_uid()) {
        Some(program)
    } else {
        log::warn!(
            "admin: {} could be changed by someone else (or is gone): not run as root",
            program.display()
        );
        None
    }
}

/// What [`POLICY_ARG`] does.
pub(super) fn print_policy() -> ExitCode {
    let mut words: Vec<admin::PolicyWords> = crate::texts::locales()
        .map(|locale| admin::PolicyWords {
            // polkit names languages the POSIX way, `zh_TW`; English is the default.
            locale: if locale == "en" {
                String::new()
            } else {
                locale.replace('-', "_")
            },
            description: t!("elevate.polkit_description", locale = locale).into_owned(),
            message: t!("elevate.polkit_message", locale = locale).into_owned(),
        })
        .collect();
    words.sort_by_key(|w| !w.locale.is_empty());
    crate::bench_index::console::stdout(&admin::policy(&words));
    ExitCode::SUCCESS
}

/// What Arke's program does first: with [`admin::HELPER_ARG`], it is the helper (which refuses
/// to run unless `pkexec` started it as root); started by `pkexec` for anything else, it runs
/// nothing as root. `None`: neither, Arke starts as usual.
pub(super) fn helper(args: &[String]) -> Option<ExitCode> {
    if args.get(1).map(String::as_str) == Some(admin::HELPER_ARG) {
        return Some(admin::run_helper());
    }
    // The search service's setup ([`run_program`]): `--indexd install` checks that the user it
    // adds is the one `pkexec` asked for.
    if let [_, indexd, command, ..] = args
        && indexd == crate::INDEXD_ARG
        && (command == "install" || command == "uninstall")
    {
        return None;
    }
    std::env::var_os("PKEXEC_UID").is_some().then(|| {
        let _ = io::stderr().write_all(
            b"arke: started by pkexec, it runs only --admin-helper and --indexd install|uninstall\n",
        );
        ExitCode::from(2)
    })
}

/// Runs Arke's program `exe` with `args` as root (the search service's setup, `--indexd
/// install`): `pkexec` asks for permission, with its own words, and this waits for it to end.
/// Its exit code; a "no" or a closed prompt is `PermissionDenied`, no `pkexec` or a program
/// others could change `Unsupported`.
pub(super) fn run_program(exe: &Path, args: &str) -> io::Result<u32> {
    let (Some(pkexec), Some(program)) = (pkexec(), program()) else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    if exe.canonicalize().ok() != program.canonicalize().ok() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only Arke's own program runs as root",
        ));
    }
    let status = Command::new(pkexec)
        .arg("--disable-internal-agent")
        .arg(program)
        .args(args.split_whitespace())
        .stdin(Stdio::null())
        .status()?;
    match status.code() {
        // A "no", or the prompt closed.
        Some(126 | 127) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not allowed",
        )),
        Some(code) => Ok(u32::try_from(code).unwrap_or(u32::MAX)),
        None => Err(io::Error::other(format!("ended by a signal: {status}"))),
    }
}

/// Whether an operation on `paths` refused for lack of permission could go through as root, as
/// far as can be told without reading anything (it is asked on the UI thread): Arke isn't root
/// already, and the paths are on this disk, not a remote place's or an archive's. The rest, which
/// needs the disk (`pkexec` there, Arke's program safe to run as root, no share or FUSE mount on
/// the way), is checked by [`run`] on the job's thread before anything asks for permission.
pub(super) fn can_elevate(paths: &[PathBuf]) -> bool {
    !admin::is_root()
        && paths
            .iter()
            .all(|path| path.is_absolute() && !arke_core::site::off_disk(path))
}

/// The paths of `op` as the explorer offers it for elevation, for the checks [`can_elevate`]
/// leaves to [`run`].
fn op_paths(op: &FileOp) -> Vec<&Path> {
    match op {
        FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => sources
            .iter()
            .chain(std::iter::once(dest))
            .map(PathBuf::as_path)
            .collect(),
        FileOp::Delete { paths, .. } => paths.iter().map(PathBuf::as_path).collect(),
        FileOp::Rename { path, .. } => vec![path],
        FileOp::RenameMany { items } => items.iter().map(|(p, _)| p.as_path()).collect(),
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => vec![parent],
    }
}

/// The paths of `op` administrator permission doesn't reach: on a share or a FUSE mount, or
/// with one mounted inside (a share has permissions of its own, root can't see into the user's
/// FUSE mounts, such as GVfs's, and one that stops answering would hang a helper the user can't
/// stop). Each fails as refused, saying why, and nothing asks for permission.
fn out_of_reach(op: &FileOp, all: &[mounts::Mount]) -> Vec<ItemFailure> {
    op_paths(op)
        .into_iter()
        .filter(|path| !on_local_disks(path, all))
        .map(|path| {
            ItemFailure::new(
                path.to_path_buf(),
                FailReason::AccessDenied,
                t!("elevate.not_here").into_owned(),
            )
        })
        .collect()
}

/// Whether `path`, and everything mounted inside it, is on this machine's own disks: no share
/// and no FUSE mount, among `all`.
fn on_local_disks(path: &Path, all: &[mounts::Mount]) -> bool {
    let remote = |m: &mounts::Mount| m.is_network() || m.fs_type.starts_with("fuse.");
    mounts::mount_of(all, path).is_none_or(|m| !remote(m))
        && !all.iter().any(|m| m.point.starts_with(path) && remote(m))
}

/// Runs `op` as root: `pkexec` asks for permission, then the helper runs it, its progress going
/// to `progress`; setting `progress.cancel` stops it before the next item (or, while the prompt
/// is up, ends the prompt). Before anything asks: paths administrator permission doesn't reach
/// fail as refused ([`out_of_reach`]), and without `pkexec`, or with a program of Arke's others
/// could change ([`program`]), it fails as [`ShellError::NoAdminPrompt`]. Background thread.
pub(super) fn run(op: &SettledOp, progress: &Arc<OpProgress>) -> Result<OpOutcome, ShellError> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "an operation as administrator must not run on the UI thread"
    );
    match &op.op {
        FileOp::Delete {
            paths,
            recycle: true,
        } => {
            let failed = paths
                .iter()
                .map(|p| ItemFailure::new(p.clone(), FailReason::NoRecycleBin, String::new()))
                .collect();
            return Err(ShellError::Items { failed });
        }
        // Every item was skipped when its name was settled: nothing to ask permission for.
        FileOp::Copy { .. } | FileOp::Move { .. } if op.items.is_empty() => {
            return Ok(OpOutcome::Done);
        }
        _ => {}
    }
    let Some(request) = admin::request(op, &t!("fail.into_itself")) else {
        return Err(ShellError::Unsupported);
    };
    let failed = out_of_reach(&op.op, &mounts::mounts());
    if !failed.is_empty() {
        return Err(ShellError::Items { failed });
    }
    let (Some(pkexec), Some(program)) = (pkexec(), program()) else {
        return Err(ShellError::NoAdminPrompt);
    };
    let mut command = Command::new(pkexec);
    // No prompt in the terminal Arke may have been started from: the desktop's agent or none.
    command
        .arg("--disable-internal-agent")
        .arg(program)
        .arg(admin::HELPER_ARG);
    run_with(command, request, progress, ABANDON_AFTER)
}

/// Runs `request` in the helper `command` starts (`pkexec` and Arke's program, or a test's
/// stand-in): waits for it to say it runs, sends the request and the cancel, passes progress on
/// and returns how it ended. Once cancelled, it waits `abandon_after` for the helper to stop.
fn run_with(
    mut command: Command,
    request: admin::Request,
    progress: &Arc<OpProgress>,
    abandon_after: Duration,
) -> Result<OpOutcome, ShellError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            log::warn!("admin: pkexec couldn't start: {error}");
            return Err(match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => {
                    ShellError::NoAdminPrompt
                }
                _ => ShellError::Io(error),
            });
        }
    };
    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("no pipes to the admin helper").into());
    };
    let (errors, error_reader) = read_errors(stderr)?;
    let reports = read_reports(stdout)?;

    // The prompt is up until the helper says it runs: a cancel ends the prompt (`pkexec` runs
    // as the user until then, so it can be stopped).
    let mut killed = false;
    let ready = loop {
        match reports.recv_timeout(POLL) {
            Ok(FromHelper::Ready) => break true,
            Ok(other) => log::warn!("admin: {other:?} before the helper was ready"),
            Err(flume::RecvTimeoutError::Timeout) => {
                if !killed && progress.cancel.load(Ordering::Relaxed) {
                    killed = child.kill().is_ok();
                }
            }
            Err(flume::RecvTimeoutError::Disconnected) => break false,
        }
    };
    if !ready {
        let status = child.wait()?;
        // What `pkexec` said, all of it, to tell why it ended (not when stopped here: nothing
        // to tell, and nothing to wait for).
        if !killed {
            let _ = error_reader.join();
        }
        let errors = errors.lock().clone();
        return ended_before_ready(status, &errors, killed, progress);
    }
    progress.approved.store(true, Ordering::Relaxed);
    send(&mut stdin, &ToHelper::Run(Box::new(request)));
    let mut cancelled_at = None;
    let outcome = loop {
        match reports.recv_timeout(POLL) {
            Ok(FromHelper::Progress(now)) => now.store(progress),
            Ok(FromHelper::Done(outcome)) => break Some(outcome),
            Ok(FromHelper::Ready) => {}
            Err(flume::RecvTimeoutError::Timeout) => match cancelled_at {
                None if progress.cancel.load(Ordering::Relaxed) => {
                    cancelled_at = Some(Instant::now());
                    send(&mut stdin, &ToHelper::Cancel);
                }
                Some(at) if at.elapsed() >= abandon_after => {
                    return Err(abandon(child, stdin));
                }
                _ => {}
            },
            Err(flume::RecvTimeoutError::Disconnected) => break None,
        }
    };
    // The end of its input tells the helper Arke is done with it.
    drop(stdin);
    let status = child.wait();
    let _ = error_reader.join();
    if let Some(outcome) = outcome {
        outcome.into_result().map_err(ShellError::from)
    } else {
        log::warn!("admin: the helper ended without saying how: {status:?}");
        Err(io::Error::other(t!("ops.crashed").into_owned()).into())
    }
}

/// Stops waiting for a helper that didn't stop when cancelled: it runs as root, so Arke can't
/// end it. Its input is closed (it stops once its item lets it), and a thread waits for it to
/// end, so it doesn't stay a zombie. The job ends, saying the operation may still finish.
fn abandon(mut child: std::process::Child, stdin: std::process::ChildStdin) -> ShellError {
    log::warn!("admin: the helper didn't stop when cancelled: no longer waited for");
    drop(stdin);
    let reaped = std::thread::Builder::new()
        .name("admin-abandoned".into())
        .spawn(move || {
            let status = child.wait();
            log::info!("admin: the abandoned helper ended: {status:?}");
        });
    if let Err(error) = reaped {
        log::warn!("admin: nothing waits for the abandoned helper: {error}");
    }
    io::Error::other(t!("elevate.abandoned").into_owned()).into()
}

/// Sends `message` to the helper; one that doesn't get there is logged, the helper's end (or
/// its silence) telling the rest.
fn send(stdin: &mut impl Write, message: &ToHelper) {
    let sent = admin::encode(message)
        .and_then(|line| writeln!(stdin, "{line}"))
        .and_then(|()| stdin.flush());
    if let Err(error) = sent {
        log::warn!("admin: a message didn't reach the helper: {error}");
    }
}

/// Reads what `pkexec` and the helper write to stderr ([`drain_errors`]) on a thread of its own.
fn read_errors(
    stderr: std::process::ChildStderr,
) -> io::Result<(Arc<Mutex<String>>, std::thread::JoinHandle<()>)> {
    let errors = Arc::new(Mutex::new(String::new()));
    let kept = Arc::clone(&errors);
    let reader = std::thread::Builder::new()
        .name("admin-stderr".into())
        .spawn(move || drain_errors(stderr, &kept))?;
    Ok((errors, reader))
}

/// Reads `input` to its end: each line logged, and the first [`ERRORS_KEPT`] bytes kept in
/// `kept`, for telling why `pkexec` ended. Every byte is read, whatever the lines are (very
/// long, not UTF-8), or a writer blocked on a full pipe would never end.
fn drain_errors(input: impl io::Read, kept: &Mutex<String>) {
    /// The most of one line logged and kept; the rest of it is read and left out.
    const LINE_MAX: usize = 4096;
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    let end_line = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).into_owned();
        line.clear();
        log::warn!("admin: {text}");
        let mut kept = kept.lock();
        if kept.len() + text.len() < ERRORS_KEPT {
            kept.push_str(&text);
            kept.push('\n');
        }
    };
    loop {
        let chunk = match io::BufRead::fill_buf(&mut input) {
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                log::debug!("admin: stderr unreadable: {error}");
                break;
            }
        };
        let (part, ends) = match chunk.iter().position(|&b| b == b'\n') {
            Some(at) => (&chunk[..at], at + 1),
            None => (chunk, chunk.len()),
        };
        let room = LINE_MAX.saturating_sub(line.len());
        line.extend_from_slice(&part[..part.len().min(room)]);
        let newline = ends > part.len();
        io::BufRead::consume(&mut input, ends);
        if newline {
            end_line(&mut line);
        }
    }
    if !line.is_empty() {
        end_line(&mut line);
    }
}

/// Reads the helper's reports, one per line, until its stdout ends (the channel then
/// disconnects). Lines too long or not reports are left out.
fn read_reports(stdout: std::process::ChildStdout) -> io::Result<flume::Receiver<FromHelper>> {
    let (tx, reports) = flume::unbounded();
    std::thread::Builder::new()
        .name("admin-stdout".into())
        .spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match admin::read_line(&mut stdout, admin::MAX_REPORT) {
                    Ok(Some(line)) => match admin::decode::<FromHelper>(&line) {
                        Some(report) => {
                            if tx.send(report).is_err() {
                                break;
                            }
                        }
                        None => log::debug!("admin: not a report: {line}"),
                    },
                    Ok(None) => break,
                    Err(error) => {
                        log::warn!("admin: unreadable report: {error}");
                        break;
                    }
                }
            }
        })?;
    Ok(reports)
}

/// How the run ended when the helper never said it runs: the user said no or closed the prompt
/// (`pkexec` 126, or 127 "Not authorized"), which changes nothing and is asked again; no agent to
/// ask with, a failure; or Arke stopped the prompt (`killed`).
fn ended_before_ready(
    status: ExitStatus,
    errors: &str,
    killed: bool,
    progress: &OpProgress,
) -> Result<OpOutcome, ShellError> {
    match status.code() {
        _ if killed => Ok(OpOutcome::Cancelled),
        Some(127) if errors.contains("authentication agent") || errors.contains("setuid") => {
            Err(ShellError::NoAdminPrompt)
        }
        Some(126 | 127) => {
            progress.refused.store(true, Ordering::Relaxed);
            Ok(OpOutcome::Cancelled)
        }
        code => {
            log::warn!("admin: pkexec or the helper ended with {code:?}");
            Err(io::Error::other(t!("ops.crashed").into_owned()).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// The helper process in tests: the test binary started by [`helper_command`] runs only
    /// this, serving the request as the user running the tests (no `pkexec`, no root).
    #[test]
    #[ignore = "started by the admin tests as their helper process"]
    #[expect(
        clippy::print_stdout,
        reason = "ends the harness's line so reports start on their own"
    )]
    fn helper_child() {
        if std::env::var_os("ARKE_ADMIN_HELPER_CHILD").is_some() {
            println!();
            let code = admin::serve_stdio(admin::current_uid());
            std::process::exit(i32::from(code != ExitCode::SUCCESS));
        }
    }

    /// This test binary as the helper ([`helper_child`]), in place of `pkexec` and Arke.
    fn helper_command() -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "platform::linux::admin::tests::helper_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("ARKE_ADMIN_HELPER_CHILD", "1");
        command
    }

    /// A stand-in for `pkexec` that ends as it would, with what it says.
    fn pkexec_ending(code: i32, says: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &format!("echo '{says}' >&2; exit {code}")]);
        command
    }

    fn run_in_helper(op: SettledOp) -> (Result<OpOutcome, ShellError>, Arc<OpProgress>) {
        let progress = Arc::new(OpProgress::default());
        let request = admin::request(&op, "into itself").unwrap();
        let result = run_with(helper_command(), request, &progress, ABANDON_AFTER);
        (result, progress)
    }

    /// A folder only the user may change, whatever their umask: the helper trusts it.
    fn private_dir() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        tmp
    }

    /// The helper process, as the user running the tests: copies, moves, deletes for good,
    /// renames and makes folders in temporary folders, reports progress and failures (one
    /// refused by the system, one in a folder others may write to), and says it was approved.
    #[test]
    fn the_helper_runs_each_operation() {
        let tmp = private_dir();
        let root = tmp.path();
        let dest = root.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o666)).unwrap();
        fs::write(root.join("b.txt"), b"b").unwrap();

        let copy = SettledOp::unchecked(FileOp::Copy {
            sources: vec![root.join("a.txt")],
            dest: dest.clone(),
        });
        let (result, progress) = run_in_helper(copy);
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert!(progress.approved.load(Ordering::Relaxed));
        assert!(!progress.refused.load(Ordering::Relaxed));
        assert_eq!(
            progress.done.load(Ordering::Relaxed),
            1,
            "progress came back"
        );
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"a");
        let copied = fs::metadata(dest.join("a.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            copied & 0o777,
            0o644,
            "nobody else may write to a copy made as root"
        );

        let moved = SettledOp::unchecked(FileOp::Move {
            sources: vec![root.join("b.txt")],
            dest: dest.clone(),
        });
        assert!(matches!(run_in_helper(moved).0, Ok(OpOutcome::Done)));
        assert!(dest.join("b.txt").is_file() && !root.join("b.txt").exists());

        let rename = SettledOp::plain(FileOp::Rename {
            path: dest.join("b.txt"),
            new_name: "c.txt".into(),
        });
        assert!(matches!(run_in_helper(rename).0, Ok(OpOutcome::Done)));
        assert!(dest.join("c.txt").is_file());

        let new_folder = SettledOp::plain(FileOp::NewFolder {
            parent: dest.clone(),
            name: "New folder".into(),
        });
        assert!(matches!(run_in_helper(new_folder).0, Ok(OpOutcome::Done)));
        let made = fs::metadata(dest.join("New folder")).unwrap();
        assert_eq!(made.permissions().mode() & 0o777, 0o755, "umask 022");

        let delete = SettledOp::plain(FileOp::Delete {
            paths: vec![dest.join("c.txt"), dest.join("New folder")],
            recycle: false,
        });
        assert!(matches!(run_in_helper(delete).0, Ok(OpOutcome::Done)));
        assert!(!dest.join("c.txt").exists() && !dest.join("New folder").exists());

        // Refused by the system (the user can't write there, the helper isn't root here).
        let locked = root.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("x"), b"x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let refused = SettledOp::plain(FileOp::Delete {
            paths: vec![locked.join("x")],
            recycle: false,
        });
        let result = run_in_helper(refused).0;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        match result {
            Err(ShellError::Items { failed }) => {
                assert_eq!(failed.len(), 1);
                assert_eq!(failed[0].path, locked.join("x"));
                assert_eq!(failed[0].reason, FailReason::AccessDenied);
            }
            other => panic!("{other:?}"),
        }
        assert!(locked.join("x").exists());

        // Refused by the helper: anyone may write to the folder on its way.
        let open = root.join("open");
        fs::create_dir(&open).unwrap();
        fs::write(open.join("y"), b"y").unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        let unsafe_place = SettledOp::plain(FileOp::Delete {
            paths: vec![open.join("y")],
            recycle: false,
        });
        assert!(matches!(
            run_in_helper(unsafe_place).0,
            Err(ShellError::Items { failed }) if failed[0].reason == FailReason::AccessDenied
        ));
        assert!(open.join("y").exists(), "nothing ran");
    }

    /// A "no" at the prompt, or the prompt closed, changes nothing and reads as a refusal, as a
    /// "no" to UAC on Windows: the card asks again. No agent to ask with is a failure instead,
    /// and so is `pkexec` missing; none of them waits.
    #[test]
    fn a_declined_prompt_is_a_refusal() {
        let request = || {
            admin::request(
                &SettledOp::plain(FileOp::NewFolder {
                    parent: PathBuf::from("/opt"),
                    name: "x".into(),
                }),
                "",
            )
            .unwrap()
        };
        let declined = [
            (
                126,
                "Error executing command as another user: Request dismissed",
            ),
            (
                127,
                "Error executing command as another user: Not authorized",
            ),
        ];
        for (code, says) in declined {
            let progress = Arc::new(OpProgress::default());
            let result = run_with(
                pkexec_ending(code, says),
                request(),
                &progress,
                ABANDON_AFTER,
            );
            assert!(
                matches!(result, Ok(OpOutcome::Cancelled)),
                "{code}: {result:?}"
            );
            assert!(progress.refused.load(Ordering::Relaxed), "{code}");
            assert!(!progress.approved.load(Ordering::Relaxed));
        }

        let progress = Arc::new(OpProgress::default());
        let no_agent = pkexec_ending(
            127,
            "Error executing command as another user: No authentication agent found.",
        );
        let result = run_with(no_agent, request(), &progress, ABANDON_AFTER);
        assert!(
            matches!(result, Err(ShellError::NoAdminPrompt)),
            "{result:?}"
        );
        assert!(!progress.refused.load(Ordering::Relaxed));

        let missing = Command::new("/nonexistent/pkexec");
        let result = run_with(missing, request(), &progress, ABANDON_AFTER);
        assert!(
            matches!(result, Err(ShellError::NoAdminPrompt)),
            "{result:?}"
        );

        let crashed = pkexec_ending(1, "something else");
        let result = run_with(crashed, request(), &progress, ABANDON_AFTER);
        assert!(matches!(result, Err(ShellError::Io(_))), "{result:?}");
        assert!(!progress.refused.load(Ordering::Relaxed));
    }

    /// Cancelled while the prompt is up: the prompt is stopped, nothing ran, and it isn't a
    /// refusal.
    #[test]
    fn a_cancel_while_asking_stops_the_prompt() {
        let progress = Arc::new(OpProgress::default());
        progress.cancel.store(true, Ordering::Relaxed);
        let mut asking = Command::new("/bin/sh");
        asking.args(["-c", "exec sleep 30"]);
        let request = admin::request(
            &SettledOp::plain(FileOp::NewFolder {
                parent: PathBuf::from("/opt"),
                name: "x".into(),
            }),
            "",
        )
        .unwrap();
        let started = std::time::Instant::now();
        let result = run_with(asking, request, &progress, ABANDON_AFTER);
        assert!(matches!(result, Ok(OpOutcome::Cancelled)), "{result:?}");
        assert!(!progress.refused.load(Ordering::Relaxed));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A helper that doesn't stop when cancelled (stuck on an item) is waited for a while,
    /// then no longer: the job ends, saying the operation may still finish.
    #[test]
    fn a_helper_that_ignores_the_cancel_is_abandoned() {
        let progress = Arc::new(OpProgress::default());
        progress.cancel.store(true, Ordering::Relaxed);
        let mut stuck = Command::new("/bin/sh");
        stuck.args(["-c", "echo '\"ready\"'; exec sleep 5"]);
        let request = admin::request(
            &SettledOp::plain(FileOp::NewFolder {
                parent: PathBuf::from("/opt"),
                name: "x".into(),
            }),
            "",
        )
        .unwrap();
        let started = std::time::Instant::now();
        let result = run_with(stuck, request, &progress, Duration::from_millis(300));
        assert!(progress.approved.load(Ordering::Relaxed), "it said it runs");
        match result {
            Err(ShellError::Io(error)) => {
                assert_eq!(error.to_string(), t!("elevate.abandoned"));
            }
            other => panic!("{other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(4), "not waited out");
    }

    /// Error output is read to its end whatever its lines are (very long, not UTF-8), so the
    /// writer is never left blocked on a full pipe, and what comes after them is still seen.
    #[test]
    fn error_output_is_drained_whatever_its_lines() {
        let mut output = vec![b'x'; 1024 * 1024];
        output.extend(b"\n\xff\xfe not UTF-8\n");
        output.extend(b"Error executing command as another user: No authentication agent found.");
        let kept = Mutex::new(String::new());
        drain_errors(io::Cursor::new(output), &kept);
        let kept = kept.into_inner();
        assert!(kept.contains("No authentication agent found."), "{kept:?}");
        assert!(kept.contains("not UTF-8"));
        assert!(kept.len() <= ERRORS_KEPT);

        // Through a real pipe: a writer of more than a pipe holds ends.
        let mut writer = Command::new("/bin/sh");
        writer.args([
            "-c",
            "head -c 2000000 /dev/zero | tr '\\0' 'x' >&2; echo >&2; \
             echo 'No authentication agent' >&2; exit 127",
        ]);
        let request = admin::request(
            &SettledOp::plain(FileOp::NewFolder {
                parent: PathBuf::from("/opt"),
                name: "x".into(),
            }),
            "",
        )
        .unwrap();
        let progress = Arc::new(OpProgress::default());
        let result = run_with(writer, request, &progress, ABANDON_AFTER);
        assert!(
            matches!(result, Err(ShellError::NoAdminPrompt)),
            "{result:?}"
        );
    }

    /// A delete to the trash never asks: there is no trash for root, so its items come back as
    /// having none, for Arke to ask about deleting them for good.
    #[test]
    fn a_delete_to_the_trash_asks_about_deleting_for_good() {
        let op = SettledOp::plain(FileOp::Delete {
            paths: vec![PathBuf::from("/opt/a"), PathBuf::from("/opt/b")],
            recycle: true,
        });
        let progress = Arc::new(OpProgress::default());
        match run(&op, &progress) {
            Err(ShellError::Items { failed }) => {
                assert_eq!(failed.len(), 2);
                assert!(failed.iter().all(|f| f.reason == FailReason::NoRecycleBin));
            }
            other => panic!("{other:?}"),
        }
        assert!(!progress.approved.load(Ordering::Relaxed));
        assert!(!progress.refused.load(Ordering::Relaxed));
    }

    /// Only local places, and never a network share or a user's FUSE mount.
    #[test]
    fn only_local_places_can_elevate() {
        assert!(!can_elevate(&[PathBuf::from("sftp://host/x")]));
        assert!(!can_elevate(&[PathBuf::from("relative")]));
        if !admin::is_root() {
            assert!(can_elevate(&[PathBuf::from("/usr/local")]));
        }

        let mount = |point: &str, fs_type: &str| mounts::Mount {
            point: PathBuf::from(point),
            fs_type: fs_type.into(),
            source: String::new(),
            options: Vec::new(),
        };
        let all = [
            mount("/", "ext4"),
            mount("/srv/chroot/nas", "nfs4"),
            mount("/srv/mine/sshfs", "fuse.sshfs"),
            mount("/srv/disk", "xfs"),
        ];
        assert!(on_local_disks(Path::new("/srv/disk/a"), &all));
        assert!(on_local_disks(Path::new("/srv/chroot/etc"), &all));
        assert!(
            !on_local_disks(Path::new("/srv/chroot"), &all),
            "a share inside"
        );
        assert!(
            !on_local_disks(Path::new("/srv/chroot/nas/x"), &all),
            "on a share"
        );
        assert!(!on_local_disks(Path::new("/srv"), &all), "FUSE inside");

        // What can't be reached fails as refused, saying why, before anything asks.
        let copy = FileOp::Copy {
            sources: vec![
                PathBuf::from("/srv/disk/a"),
                PathBuf::from("/srv/chroot/nas/b"),
            ],
            dest: PathBuf::from("/srv/chroot/etc"),
        };
        let failed = out_of_reach(&copy, &all);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].path, Path::new("/srv/chroot/nas/b"));
        assert_eq!(failed[0].reason, FailReason::AccessDenied);
        assert_eq!(failed[0].detail, t!("elevate.not_here"));
    }

    /// `can_elevate` is asked on the UI thread, so it reads nothing (`Shell::can_elevate`):
    /// whatever needs the disk is left to `run`, on the job's thread.
    #[test]
    fn can_elevate_reads_nothing() {
        let source = include_str!("admin.rs");
        let start = source
            .find("pub(super) fn can_elevate(")
            .expect("can_elevate is here");
        let body = &source[start..];
        let body = &body[..body.find("\n}\n").expect("its end")];
        for reads in [
            "mounts::",
            "pkexec(",
            "program(",
            "trusted_program",
            "std::fs",
            "metadata",
            "current_exe",
            "Command",
        ] {
            assert!(!body.contains(reads), "can_elevate calls {reads}");
        }
    }
}
