// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Which programs have a file or folder open, from `/proc`, as `fuser` and `lsof` find them: a
//! program's open files, its current folder and the program file it runs. Only the user's own
//! programs can be looked into, which are the ones the user can close.
//!
//! Linux locks are advisory, so an open file is still copied, moved and deleted; what an open
//! file stops is unmounting the disk it is on ("target is busy") and writing a program file that
//! runs (`ETXTBSY`). So this names who holds a disk being ejected or a program being replaced,
//! and tells whether a file is still being written, as a paste of files that are still arriving
//! waits for (`late_files` in the app).
//!
//! Only reads: nothing is closed or stopped. Reads every process's open files, a few thousand
//! links on a desktop: a background thread.

use std::path::{Path, PathBuf};

use crate::types::Holder;

/// How a program has an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    /// It has the file open for reading only.
    Reads,
    /// It has the file open for writing.
    Writes,
    /// It runs there: its current folder, or the program file it runs.
    Runs,
}

/// No process has this id, so no process is left out.
const NONE: u32 = 0;

/// The programs that have `path` open, or for a folder anything inside it, or run in it: once
/// each, in process id order. Never this process: the user is asked to close the others.
pub fn holders(path: &Path) -> Vec<Holder> {
    holders_in(Path::new("/proc"), path, std::process::id())
}

/// Whether a program, this one too, has the file `path` open.
pub fn is_open(path: &Path) -> bool {
    uses_in(Path::new("/proc"), path, NONE)
        .iter()
        .any(|&(_, how)| how != Use::Runs)
}

/// Whether a program, this one too, has the file `path` open for writing: it may not be done
/// with it yet.
pub fn is_being_written(path: &Path) -> bool {
    uses_in(Path::new("/proc"), path, NONE)
        .iter()
        .any(|&(_, how)| how == Use::Writes)
}

/// A file among `paths`, or inside the folders among them, that a program, this one too, has open
/// for writing. The programs are looked through once, however many paths there are.
pub fn written_among(paths: &[PathBuf]) -> Option<PathBuf> {
    written_among_in(Path::new("/proc"), paths)
}

fn written_among_in(proc: &Path, paths: &[PathBuf]) -> Option<PathBuf> {
    let wanted: Vec<PathBuf> = paths
        .iter()
        .flat_map(|path| std::iter::once(path.clone()).chain(std::fs::canonicalize(path).ok()))
        .collect();
    for process in std::fs::read_dir(proc).ok()?.filter_map(Result::ok) {
        let is_process = process
            .file_name()
            .to_str()
            .is_some_and(|name| name.parse::<u32>().is_ok());
        if !is_process {
            continue;
        }
        let process = process.path();
        let Ok(fds) = std::fs::read_dir(process.join("fd")) else {
            continue;
        };
        for fd in fds.filter_map(Result::ok) {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let info = process.join("fdinfo").join(fd.file_name());
            if is_wanted(&target, &wanted) && opened_for_writing(&info) {
                return Some(target);
            }
        }
    }
    None
}

fn holders_in(proc: &Path, path: &Path, own: u32) -> Vec<Holder> {
    let mut pids: Vec<u32> = uses_in(proc, path, own)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect();
    pids.dedup();
    pids.into_iter()
        .map(|pid| Holder {
            app: program_name(&proc.join(pid.to_string())),
            pid,
        })
        .collect()
}

/// What each process (by id, ascending) does with `path` or the items inside it.
fn uses_in(proc: &Path, path: &Path, own: u32) -> Vec<(u32, Use)> {
    // The links in /proc name items by their real path, so `path` is resolved too; a link
    // to the item counts as well as the item.
    let mut wanted = vec![path.to_path_buf()];
    if let Ok(real) = std::fs::canonicalize(path)
        && real != path
    {
        wanted.push(real);
    }
    let Ok(entries) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&pid| pid != own)
        .collect();
    pids.sort_unstable();
    let mut uses = Vec::new();
    for pid in pids {
        let process = proc.join(pid.to_string());
        let runs_there = ["cwd", "exe", "root"]
            .iter()
            .filter_map(|link| std::fs::read_link(process.join(link)).ok())
            .any(|target| is_wanted(&target, &wanted) && target != Path::new("/"));
        if runs_there {
            uses.push((pid, Use::Runs));
        }
        let Ok(fds) = std::fs::read_dir(process.join("fd")) else {
            continue;
        };
        for fd in fds.filter_map(Result::ok) {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            if !is_wanted(&target, &wanted) {
                continue;
            }
            let info = process.join("fdinfo").join(fd.file_name());
            let how = if opened_for_writing(&info) {
                Use::Writes
            } else {
                Use::Reads
            };
            uses.push((pid, how));
        }
    }
    uses
}

/// Whether a link in `/proc` points at one of `wanted` or inside it. A file deleted while open
/// is named with " (deleted)" after its path, and is no longer the one asked about.
fn is_wanted(target: &Path, wanted: &[PathBuf]) -> bool {
    wanted.iter().any(|path| target.starts_with(path))
}

/// Whether the open file `/proc/<pid>/fdinfo/<fd>` describes was opened for writing: its
/// `flags` line, in octal, has `O_WRONLY` or `O_RDWR`.
fn opened_for_writing(fdinfo: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(fdinfo) else {
        return false;
    };
    text.lines()
        .find_map(|line| line.strip_prefix("flags:"))
        .and_then(|flags| i32::from_str_radix(flags.trim(), 8).ok())
        .is_some_and(|flags| matches!(flags & libc::O_ACCMODE, libc::O_WRONLY | libc::O_RDWR))
}

/// The name a program goes by: its program file's name, else the kernel's short name for it.
fn program_name(process: &Path) -> String {
    std::fs::read_link(process.join("exe"))
        .ok()
        .and_then(|exe| {
            let name = exe.file_name()?.to_string_lossy().into_owned();
            Some(name.strip_suffix(" (deleted)").unwrap_or(&name).to_owned())
        })
        .or_else(|| {
            std::fs::read_to_string(process.join("comm"))
                .ok()
                .map(|comm| comm.trim_end().to_owned())
        })
        .unwrap_or_else(|| {
            process
                .file_name()
                .map_or_default(|pid| pid.to_string_lossy().into_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A fake `/proc` with one process: its links and the flags of its open files.
    struct Process<'a> {
        pid: u32,
        exe: &'a Path,
        cwd: &'a Path,
        fds: &'a [(&'a Path, &'a str)],
    }

    fn fake_proc(root: &Path, processes: &[Process<'_>]) -> PathBuf {
        let proc = root.join("proc");
        for process in processes {
            let dir = proc.join(process.pid.to_string());
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            std::fs::create_dir_all(dir.join("fdinfo")).unwrap();
            symlink(process.exe, dir.join("exe")).unwrap();
            symlink(process.cwd, dir.join("cwd")).unwrap();
            symlink("/", dir.join("root")).unwrap();
            for (n, (target, flags)) in process.fds.iter().enumerate() {
                symlink(target, dir.join("fd").join(n.to_string())).unwrap();
                std::fs::write(
                    dir.join("fdinfo").join(n.to_string()),
                    format!("pos:\t0\nflags:\t{flags}\nmnt_id:\t1\n"),
                )
                .unwrap();
            }
        }
        std::fs::create_dir_all(proc.join("self")).unwrap();
        proc
    }

    /// Who reads, who writes and who runs in a folder are told apart; this process never
    /// counts; a folder is held by what is open inside it.
    #[test]
    fn programs_holding_items_are_found_in_proc() {
        let tmp = tempfile::tempdir().unwrap();
        let disk = tmp.path().join("disk");
        std::fs::create_dir_all(disk.join("sub")).unwrap();
        let (doc, log, other) = (
            disk.join("doc.txt"),
            disk.join("sub/log"),
            tmp.path().join("x"),
        );
        for file in [&doc, &log, &other] {
            std::fs::write(file, b"").unwrap();
        }
        let proc = fake_proc(
            tmp.path(),
            &[
                Process {
                    pid: 10,
                    exe: Path::new("/usr/bin/gedit"),
                    cwd: tmp.path(),
                    fds: &[(&doc, "0100000")],
                },
                Process {
                    pid: 20,
                    exe: Path::new("/usr/bin/rsync"),
                    cwd: tmp.path(),
                    fds: &[(&log, "0100001")],
                },
                Process {
                    pid: 30,
                    exe: Path::new("/usr/bin/bash"),
                    cwd: &disk.join("sub"),
                    fds: &[(&other, "0100002")],
                },
                Process {
                    pid: 40,
                    exe: Path::new("/usr/bin/arke"),
                    cwd: &disk,
                    fds: &[(&doc, "0100002")],
                },
            ],
        );
        let names = |path: &Path| -> Vec<(String, u32)> {
            holders_in(&proc, path, 40)
                .into_iter()
                .map(|h| (h.app, h.pid))
                .collect()
        };
        assert_eq!(
            names(&disk),
            [
                ("gedit".into(), 10),
                ("rsync".into(), 20),
                ("bash".into(), 30)
            ]
        );
        assert_eq!(names(&doc), [("gedit".to_owned(), 10)]);
        assert_eq!(names(&other), [("bash".to_owned(), 30)]);
        assert!(names(&tmp.path().join("nothing")).is_empty());

        let uses = |path: &Path| uses_in(&proc, path, 40);
        assert_eq!(uses(&doc), [(10, Use::Reads)]);
        assert_eq!(uses(&log), [(20, Use::Writes)]);
        assert_eq!(uses(&other), [(30, Use::Writes)]);
        assert_eq!(
            uses(&disk.join("sub")),
            [(20, Use::Writes), (30, Use::Runs)]
        );

        let written = |paths: &[&PathBuf]| {
            let paths: Vec<PathBuf> = paths.iter().map(|p| (*p).clone()).collect();
            written_among_in(&proc, &paths)
        };
        assert_eq!(written(&[&other]), Some(other));
        assert_eq!(written(&[&disk.join("sub")]), Some(log));
        assert_eq!(written(&[&disk.join("nothing")]), None);
    }

    /// A file this test writes is found open for writing by another process, and reading only
    /// once that process reopens it so.
    #[test]
    fn a_child_writing_a_file_is_seen_in_the_real_proc() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("arriving.bin");
        std::fs::write(&file, b"").unwrap();
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exec 3>>\"$1\"; read _", "sh"])
            .arg(&file)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !is_being_written(&file) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(is_being_written(&file));
        assert!(is_open(&file));
        let pid = child.id();
        assert!(holders(&file).iter().any(|h| h.pid == pid));
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!is_open(&file));
    }
}
