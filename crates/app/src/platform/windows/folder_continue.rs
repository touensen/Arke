//! "Get access permanently" for a folder the user has no permission to open (#1069, #1085), as
//! File Explorer's Continue does; what it grants, and which folders it leaves alone, is in
//! `arke_platform::windows::folder_access`.
//!
//! - Arke itself never runs as administrator (`docs/what-arke-wont-do.md`). A separate, short run
//!   of the same exe does the change after the system's permission prompt ([`run_cli`]):
//!   `arke.exe --grant-folder-access <SID> "<folder>"`. It takes exactly those two arguments:
//!   an account's SID (a local, domain or Microsoft Entra account, never a group such as
//!   Everyone) and an absolute local folder that isn't a drive's root. It checks again that the
//!   folder isn't one of Windows' own, changes that folder's permissions only, and exits.
//! - The SID is the account Arke runs as, passed in: an administrator's account typed into the
//!   prompt runs the elevated copy as that account, and File Explorer grants the user, not the
//!   administrator.
//! - It writes no registry key and no log (it runs before Arke's log is opened); the Arke that
//!   started it logs the exit code.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::shell::{AccessGrant, ShellError};
use arke_platform::windows::folder_access;

/// `arke.exe --grant-folder-access <SID> "<folder>"`.
pub(crate) const ARG: &str = "--grant-folder-access";

/// The elevated run's exit code when the folder's permissions changed.
const DONE: u8 = 0;
/// ... when a call failed for another reason.
const FAILED: u8 = 1;
/// ... when it refused its arguments.
const REFUSED: u8 = 2;
/// ... when the folder is Windows' own, or Windows refused the change even to an administrator.
const PROTECTED: u8 = 3;

/// `ERROR_ACCESS_DENIED`.
const ACCESS_DENIED: u32 = 5;

/// What the elevated run is to do: grant `sid` access to `folder`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Job {
    pub(crate) sid: String,
    pub(crate) folder: PathBuf,
}

/// The elevated run's command line after the exe. A backslash right before the closing quote
/// would escape it (the C runtime's rules for reading a command line), so a trailing one is
/// doubled; a path can't hold a quote, so the folder stays one argument.
pub(crate) fn command_line(sid: &str, folder: &Path) -> String {
    let mut text = folder.to_string_lossy().into_owned();
    if text.ends_with('\\') {
        text.push('\\');
    }
    format!("{ARG} {sid} \"{text}\"")
}

/// Whether `sid` (string form) is a person's account: a local or domain account (`S-1-5-21-…`)
/// or a Microsoft Entra one (`S-1-12-1-…`), never a well-known group such as Everyone
/// (`S-1-1-0`) or Users (`S-1-5-32-545`).
fn is_account(sid: &str) -> bool {
    let Some(rest) = sid
        .strip_prefix("S-1-5-21-")
        .or_else(|| sid.strip_prefix("S-1-12-1-"))
    else {
        return false;
    };
    rest.split('-').all(|part| {
        !part.is_empty() && part.len() <= 10 && part.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Checks the elevated run's command line (`args` with the program first): the flag, an account's
/// SID, and an absolute folder on a drive of this computer (`C:\…`), not a drive's root, without a
/// quote. Anything else is refused (`None`).
pub(crate) fn parse(args: &[String]) -> Option<Job> {
    let [_, flag, sid, folder] = args else {
        return None;
    };
    if flag != ARG || !is_account(sid) {
        return None;
    }
    let path = Path::new(folder);
    let bytes = folder.as_bytes();
    let on_a_drive =
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !on_a_drive || folder.contains('"') || arke_core::path::parent(path).is_none() {
        return None;
    }
    Some(Job {
        sid: sid.clone(),
        folder: path.to_path_buf(),
    })
}

/// Does `job` (in the elevated run): refuses Windows' own folders, then grants. The exit code.
fn perform(job: &Job) -> u8 {
    if folder_access::protection(&job.folder).is_some() {
        return PROTECTED;
    }
    match folder_access::grant(&job.folder, &job.sid) {
        Ok(()) => DONE,
        Err(ACCESS_DENIED) => PROTECTED,
        Err(_) => FAILED,
    }
}

/// `arke.exe --grant-folder-access <SID> "<folder>"`, started elevated by [`grant`]; `None` for
/// any other command line.
pub(crate) fn run_cli(args: &[String]) -> Option<ExitCode> {
    if args.get(1).map(String::as_str) != Some(ARG) {
        return None;
    }
    let code = parse(args).map_or(REFUSED, |job| perform(&job));
    Some(ExitCode::from(code))
}

/// Asks for administrator approval and grants the account Arke runs as access to `folder`, for
/// good. Blocks until the prompt is answered and the elevated run is done. Background thread.
pub(crate) fn grant(folder: &Path) -> Result<AccessGrant, ShellError> {
    use arke_platform::windows::ElevateError;
    use windows::Win32::Foundation::ERROR_CANCELLED;
    let Some(sid) = super::elevation::user_sid() else {
        return Err(ShellError::Io(std::io::Error::other(
            "the account Arke runs as can't be read",
        )));
    };
    let exe = std::env::current_exe()?;
    match super::run_elevated(&exe, &command_line(&sid, folder)) {
        Ok(code) if code == u32::from(DONE) => {
            log::info!("permanent access granted to {}", folder.display());
            Ok(AccessGrant::Granted)
        }
        Ok(code) if code == u32::from(PROTECTED) => {
            log::info!(
                "permanent access to {}: refused, Windows' own",
                folder.display()
            );
            Ok(AccessGrant::Protected)
        }
        Ok(code) => {
            log::warn!(
                "permanent access to {} failed (exit code {code})",
                folder.display()
            );
            Err(ShellError::Io(std::io::Error::other(format!(
                "exit code {code}"
            ))))
        }
        Err(ElevateError::Launch(err)) if err.code() == ERROR_CANCELLED.to_hresult() => {
            log::info!("permanent access to {}: not approved", folder.display());
            Ok(AccessGrant::Declined)
        }
        // Still passing the change on to a large tree; the folder itself comes first, so it
        // opens.
        Err(ElevateError::TimedOut) => {
            log::warn!(
                "permanent access to {}: still changing what is inside after two minutes",
                folder.display()
            );
            Ok(AccessGrant::Granted)
        }
        Err(err) => {
            log::warn!("permanent access to {}: {err}", folder.display());
            Err(ShellError::Io(std::io::Error::other(err.to_string())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|&a| a.to_owned()).collect()
    }

    /// The elevated run takes its flag, a person's account and one folder on a drive here; never
    /// a group, a share, a drive's root, a relative path or more arguments.
    #[test]
    fn the_elevated_run_only_takes_an_account_and_a_local_folder() {
        assert_eq!(
            parse(&args(&["arke.exe", ARG, SID, r"C:\Users\other"])),
            Some(Job {
                sid: SID.to_owned(),
                folder: PathBuf::from(r"C:\Users\other"),
            })
        );
        let entra = "S-1-12-1-1234567890-1234567890-1234567890-1234567890";
        assert!(parse(&args(&["arke.exe", ARG, entra, r"D:\Data\x"])).is_some());
        for list in [
            &["arke.exe", ARG, SID][..],
            &["arke.exe", ARG, SID, r"C:\x", r"C:\y"][..],
            &["arke.exe", "--grant", SID, r"C:\x"][..],
            &["arke.exe", ARG, "S-1-1-0", r"C:\x"][..],
            &["arke.exe", ARG, "S-1-5-32-545", r"C:\x"][..],
            &["arke.exe", ARG, "S-1-5-18", r"C:\x"][..],
            &["arke.exe", ARG, "S-1-5-21-", r"C:\x"][..],
            &["arke.exe", ARG, "S-1-5-21-1-x-3", r"C:\x"][..],
            &["arke.exe", ARG, SID, r"C:\"][..],
            &["arke.exe", ARG, SID, r"x\y"][..],
            &["arke.exe", ARG, SID, r"\\server\share\x"][..],
            &["arke.exe", ARG, SID, r"\\?\C:\x"][..],
            &["arke.exe", ARG, SID, r#"C:\x" --y ""#][..],
            &["arke.exe", ARG, SID, ""][..],
        ] {
            assert_eq!(parse(&args(list)), None, "{list:?}");
        }
    }

    /// The command line reads back as the same two arguments, a folder ending in a backslash
    /// included.
    #[test]
    fn the_command_line_keeps_the_folder_one_argument() {
        assert_eq!(
            command_line(SID, Path::new(r"C:\Users\other")),
            format!(r#"{ARG} {SID} "C:\Users\other""#)
        );
        assert_eq!(
            command_line(SID, Path::new(r"C:\Program Data\x\")),
            format!(r#"{ARG} {SID} "C:\Program Data\x\\""#)
        );
    }

    /// What the elevated run refuses before it changes anything: Windows' own folders, told by
    /// their path alone here (only read; this test changes no permissions).
    #[test]
    fn windows_own_folders_are_refused_before_anything_changes() {
        let windows = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        for folder in [
            windows.join("ServiceProfiles"),
            PathBuf::from(r"C:\System Volume Information"),
            PathBuf::from(r"C:\Program Files\WindowsApps"),
        ] {
            assert!(
                folder_access::protection(&folder).is_some(),
                "{}",
                folder.display()
            );
        }
    }
}
