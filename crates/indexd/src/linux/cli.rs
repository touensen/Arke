// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Command line for the background service on Linux: `arke --indexd <command>`, or the
//! standalone `arke-indexd <command>` in development.
//!
//! ```text
//! arke-indexd install --user <uid>   install, or add a user (root)
//! arke-indexd uninstall              remove (root)
//! arke-indexd run                    started by systemd, not by hand
//! arke-indexd console [--state <dir>] [--runtime <dir>]   run in the foreground (development, root)
//! arke-indexd unit                   print the systemd unit install writes
//! ```

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use super::service::{self, Config, Service};
use super::{install, server};

fn fail(msg: &str) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "arke-indexd: {msg}");
    log::error!("{msg}");
    ExitCode::FAILURE
}

/// The value of a `--name value` argument.
fn value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

/// Runs one command. `prefix` is `--indexd` in Arke's own program (written into the unit on
/// install), `None` for the standalone `arke-indexd`.
pub fn run(args: Vec<String>, prefix: Option<&'static str>) -> ExitCode {
    let Some(command) = args.first() else {
        return fail("usage: arke-indexd install --user <uid> | uninstall | console | unit");
    };
    // systemd's journal keeps the time and the program's name.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp(None)
        .init();
    match command.as_str() {
        "run" => serve(Config::installed()),
        "console" => {
            let mut config = Config::installed();
            if let Some(state) = value(&args, "--state") {
                config.state = PathBuf::from(state);
            }
            if let Some(runtime) = value(&args, "--runtime") {
                config.runtime = PathBuf::from(runtime);
            }
            serve(config)
        }
        "install" => {
            let Some(uid) = value(&args, "--user").and_then(|u| u.parse::<u32>().ok()) else {
                return fail("install needs --user <uid>");
            };
            // Through `pkexec`, a user adds themselves, nobody else.
            if let Some(asker) = std::env::var_os("PKEXEC_UID")
                && asker.to_str().and_then(|a| a.parse::<u32>().ok()) != Some(uid)
            {
                return fail("pkexec's user may add only themselves");
            }
            match install::install(uid, prefix) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => fail(&format!("install failed: {err}")),
            }
        }
        "uninstall" => match install::uninstall() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => fail(&format!("uninstall failed: {err}")),
        },
        "unit" => {
            let program = std::env::current_exe().unwrap_or_default();
            let _ = write!(std::io::stdout(), "{}", install::unit(&program, prefix));
            ExitCode::SUCCESS
        }
        other => fail(&format!("unknown command: {other}")),
    }
}

/// Runs the service until systemd (or Ctrl+C) stops it, then saves the journals.
fn serve(config: Config) -> ExitCode {
    // Both before any thread: the mount namespace is the process's, and the signals are
    // blocked in every thread, to be taken by this one alone.
    if let Err(err) = service::own_mounts() {
        return fail(&format!("can't have mounts of its own: {err}"));
    }
    let signals = match block_signals() {
        Ok(signals) => signals,
        Err(err) => return fail(&format!("can't take the stop signals: {err}")),
    };
    let service = match Service::start(config.clone()) {
        Ok(service) => service,
        Err(err) => return fail(&format!("can't start: {err}")),
    };
    if let Err(err) = server::listen(std::sync::Arc::clone(&service)) {
        return fail(&format!(
            "can't listen on {}: {err}",
            config.socket().display()
        ));
    }
    // What Arke compares with its own version.
    if let Err(err) = std::fs::write(config.state.join("version"), env!("CARGO_PKG_VERSION")) {
        log::warn!("can't write the version down: {err}");
    }
    log::info!("listening on {}", config.socket().display());
    let mut signal = 0;
    // SAFETY: signals is an initialized set; signal is valid for a write.
    unsafe { libc::sigwait(&raw const signals, &raw mut signal) };
    log::info!("stopping (signal {signal})");
    let _ = std::fs::remove_file(config.socket());
    service.stop();
    ExitCode::SUCCESS
}

/// Blocks the signals that stop the service, for [`serve`] to wait for.
fn block_signals() -> std::io::Result<libc::sigset_t> {
    // SAFETY: an all-zero sigset_t is valid storage, emptied by sigemptyset before use.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: set is valid storage.
    unsafe { libc::sigemptyset(&raw mut set) };
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: set is initialized; the signal is a valid number.
        unsafe { libc::sigaddset(&raw mut set, signal) };
    }
    // SAFETY: set is initialized; the old set isn't wanted.
    let blocked =
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) };
    if blocked != 0 {
        return Err(std::io::Error::from_raw_os_error(blocked));
    }
    Ok(set)
}
