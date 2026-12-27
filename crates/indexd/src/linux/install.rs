// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Installing the service (`arke --indexd install --user <uid>`, as root through `pkexec`) and
//! removing it (`uninstall`).
//!
//! - The program systemd starts as root must be one only root can change, or whoever could
//!   change it would run what they like as root at the next boot. A package's `/usr/bin/arke`
//!   is used where it is (an update of the package updates the service at its next start);
//!   another copy, in a home folder say, is copied to `/usr/local/sbin/arke-indexd` first.
//! - Under SELinux (Fedora, RHEL) a service runs confined as `init_t`, which may not mark file
//!   systems for fanotify, unless its program is labeled as one (`bin_t`, what the folders of
//!   programs are), which moves it to `unconfined_service_t`. So the program is used where it is
//!   only from such a folder; elsewhere (`/opt`, labeled `usr_t`) it is copied as well.
//! - The unit runs it with only the rights it uses ([`unit`]).

use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::service::Config;

pub(crate) const UNIT_PATH: &str = "/etc/systemd/system/arke-indexd.service";
const UNIT_NAME: &str = "arke-indexd.service";
/// Where a program that isn't root's, or not in a folder of programs, is copied to.
const COPY_PATH: &str = "/usr/local/sbin/arke-indexd";
/// The folders of programs, labeled `bin_t` under SELinux.
const PROGRAM_DIRS: [&str; 6] = [
    "/usr/bin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/bin",
    "/sbin",
];

/// The systemd unit that runs `program` (with `prefix`, `--indexd` in Arke's own program).
pub(crate) fn unit(program: &Path, prefix: Option<&str>) -> String {
    let command = match prefix {
        Some(prefix) => format!("\"{}\" {prefix} run", program.display()),
        None => format!("\"{}\" run", program.display()),
    };
    let program = program.display();
    format!(
        "\
[Unit]
Description=Arke index service: keeps whole-computer search up to date
Documentation=https://github.com/Koimsurai/Arke/blob/main/docs/change-journal.md
After=local-fs.target
# Arke removed without removing the service first (packages run no scripts): nothing to start.
ConditionPathExists={program}

[Service]
ExecStart={command}
Restart=on-failure
RestartSec=5
# The journals, and the socket with the service's own mounts.
StateDirectory=arke-indexd
StateDirectoryMode=0755
RuntimeDirectory=arke-indexd
RuntimeDirectoryMode=0755
# fanotify and btrfs mounts; folder handles to paths; checking paths as each user.
CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_READ_SEARCH CAP_SETUID CAP_SETGID
AmbientCapabilities=
# Not NoNewPrivileges: under SELinux it would keep the service in init_t, which can't use
# fanotify on whole file systems, instead of moving it to unconfined_service_t. It runs nothing
# else, so there's no program whose privileges it could gain.
PrivateMounts=yes
ProtectSystem=strict
ProtectHome=read-only
PrivateTmp=yes
PrivateDevices=no
PrivateNetwork=yes
RestrictAddressFamilies=AF_UNIX
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native
Nice=5
IOSchedulingClass=idle
MemoryMax=1G

[Install]
WantedBy=multi-user.target
"
    )
}

/// Installs the service, or adds a user to it, and (re)starts it.
pub(crate) fn install(uid: u32, prefix: Option<&str>) -> io::Result<()> {
    need_root()?;
    not_nixos()?;
    let program = program()?;
    let config = Config::installed();
    std::fs::create_dir_all(&config.state)?;
    std::fs::set_permissions(&config.state, std::fs::Permissions::from_mode(0o755))?;
    add_user(&config.users(), uid)?;
    write(
        Path::new(UNIT_PATH),
        unit(&program, prefix).as_bytes(),
        0o644,
    )?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT_NAME])?;
    // Restarted: an update runs the new program, a new user is read at once.
    systemctl(&["restart", UNIT_NAME])?;
    log::info!("installed, running {}", program.display());
    Ok(())
}

/// Stops and removes the service, its copy of the program and its journals.
pub(crate) fn uninstall() -> io::Result<()> {
    need_root()?;
    not_nixos()?;
    if Path::new(UNIT_PATH).exists() {
        // Failing to stop it (already stopped, systemd not running) doesn't stop the removal.
        let _ = systemctl(&["disable", "--now", UNIT_NAME]);
        std::fs::remove_file(UNIT_PATH)?;
        let _ = systemctl(&["daemon-reload"]);
    }
    match std::fs::remove_file(COPY_PATH) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    match std::fs::remove_dir_all(Config::installed().state) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn need_root() -> io::Result<()> {
    // SAFETY: no arguments.
    if unsafe { libc::geteuid() } == 0 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "needs to run as root",
        ))
    }
}

/// Whether this is NixOS (it marks itself with `/etc/NIXOS`).
pub(crate) fn nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
}

/// NixOS builds `/etc` from its configuration: a unit written there would be read-only, or gone
/// at the next switch. The configuration turns the service on instead.
fn not_nixos() -> io::Result<()> {
    if nixos() {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "on NixOS, turn the service on in the system's configuration: \
             programs.arke.searchService.enable = true; from github:Koimsurai/arke-packages \
             (see its README)",
        ))
    } else {
        Ok(())
    }
}

/// The program for systemd to run: this one where only root can change it and it is in a folder
/// of programs, a copy otherwise (see the module docs).
fn program() -> io::Result<PathBuf> {
    let this = std::env::current_exe()?.canonicalize()?;
    if in_place(&this) {
        return Ok(this);
    }
    let copy = Path::new(COPY_PATH);
    if let Some(dir) = copy.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write(copy, &std::fs::read(&this)?, 0o755)?;
    Ok(copy.to_path_buf())
}

/// Whether the service can run `path` where it is.
fn in_place(path: &Path) -> bool {
    path.parent()
        .is_some_and(|dir| PROGRAM_DIRS.iter().any(|d| dir == Path::new(d)))
        && roots_alone(path)
}

/// Whether only root can change `path`: it and every folder above are root's, and nobody else
/// may write to them. Root's group writing is root (Fedora Cloud's `/` is `rwxrwxr-x`).
fn roots_alone(path: &Path) -> bool {
    path.ancestors().all(|p| {
        let alone = std::fs::symlink_metadata(p)
            .is_ok_and(|meta| only_root_writes(meta.uid(), meta.gid(), meta.mode()));
        if !alone {
            log::info!("{} can be changed by others than root", p.display());
        }
        alone
    })
}

/// Whether a file or folder of this owner, group and mode can be changed by root alone.
const fn only_root_writes(uid: u32, gid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o002 == 0 && (mode & 0o020 == 0 || gid == 0)
}

/// Adds `uid` to the users the service answers.
fn add_user(file: &Path, uid: u32) -> io::Result<()> {
    let mut users: Vec<String> = match std::fs::read_to_string(file) {
        Ok(text) => text.lines().map(|l| l.trim().to_string()).collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err),
    };
    let uid = uid.to_string();
    if !users.contains(&uid) {
        users.push(uid);
    }
    users.retain(|u| !u.is_empty());
    let mut text = users.join("\n");
    text.push('\n');
    write(file, text.as_bytes(), 0o644)
}

/// Writes a whole file through one beside it, renamed into place.
fn write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let partial = path.with_extension("partial");
    let mut file = std::fs::File::create(&partial)?;
    file.write_all(bytes)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    std::fs::rename(&partial, path)
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let status = Command::new("systemctl").args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "systemctl {} failed: {status}",
            args.join(" ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_program_with_few_rights() {
        let text = unit(Path::new("/usr/bin/arke"), Some("--indexd"));
        assert!(
            text.contains("ExecStart=\"/usr/bin/arke\" --indexd run\n"),
            "{text}"
        );
        assert!(text.contains(
            "CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_READ_SEARCH CAP_SETUID CAP_SETGID\n"
        ));
        assert!(text.contains("WantedBy=multi-user.target"));
        assert!(
            text.contains("ConditionPathExists=/usr/bin/arke\n"),
            "removed with Arke"
        );
        let text = unit(Path::new("/opt/x/arke-indexd"), None);
        assert!(text.contains("ExecStart=\"/opt/x/arke-indexd\" run\n"));
    }

    #[test]
    fn only_root_may_change_what_the_service_runs() {
        assert!(only_root_writes(0, 0, 0o40755));
        // Fedora Cloud's `/`: root's group writes.
        assert!(only_root_writes(0, 0, 0o40775));
        assert!(!only_root_writes(0, 100, 0o40775), "another group writes");
        assert!(!only_root_writes(0, 0, 0o40777), "anyone writes");
        assert!(!only_root_writes(1000, 1000, 0o100755), "a user's");
        assert!(in_place(Path::new("/usr/bin/sh")) || !roots_alone(Path::new("/usr/bin/sh")));
        assert!(
            !in_place(Path::new("/opt/arke/arke")),
            "not a folder of programs"
        );
        assert!(
            !in_place(Path::new("/usr/lib/arke")),
            "not a folder of programs"
        );
    }

    #[test]
    fn users_are_added_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("users");
        add_user(&file, 1000).unwrap();
        add_user(&file, 1001).unwrap();
        add_user(&file, 1000).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1000\n1001\n");
    }

    #[test]
    fn a_program_in_a_users_folder_is_not_roots_alone() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("arke");
        std::fs::write(&program, b"x").unwrap();
        // SAFETY: no arguments.
        if unsafe { libc::geteuid() } != 0 {
            assert!(!roots_alone(&program));
        }
        assert!(roots_alone(Path::new("/")));
    }
}
