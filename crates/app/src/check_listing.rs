// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `arke --check-listing <folder> [--out <file>]`: lists every folder below `<folder>` the way
//! Arke does and the way std does, and compares the two item by item
//! ([`arke_core::listing_check`], which says what it leaves out). For checking a drive or a file
//! system that behaves unlike the others.
//!
//! - It only reads folders, and starts nothing else: no window, log file or resident process.
//! - How far it is goes to the launching terminal now and then; the result too, and to the end of
//!   `<file>` when given. It has the names of the items that differ.
//! - The exit code is 0 when folders were compared and nothing differs.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use arke_core::listing_check::{self, Report};

use crate::bench_index::console;

/// The flag, first on the command line.
pub(crate) const ARG: &str = "--check-listing";

/// Runs the comparison; `args` is what follows [`ARG`].
pub(crate) fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    console::attach();
    let Some((folder, out)) = parse(args) else {
        console::stderr("usage: arke --check-listing <folder> [--out <file>]\n");
        return ExitCode::FAILURE;
    };
    let folder = std::path::absolute(&folder).unwrap_or(folder);
    let started = Instant::now();
    let report = listing_check::check(&folder, &|so_far| {
        console::stderr(&progress(so_far, started.elapsed()));
    });
    let text = text(&folder, &report, started.elapsed());
    console::stdout(&text);
    if let Some(out) = out
        && let Err(err) = crate::bench_list::append(&out, &text)
    {
        console::stderr(&format!("error: cannot write {}: {err}\n", out.display()));
        return ExitCode::FAILURE;
    }
    if report.folders > 0 && report.different == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The folder and the file to write to.
fn parse(mut args: impl Iterator<Item = OsString>) -> Option<(PathBuf, Option<PathBuf>)> {
    let (mut folder, mut out) = (None, None);
    while let Some(arg) = args.next() {
        if arg == "--out" {
            out = args.next().map(PathBuf::from);
        } else if !arg.is_empty() {
            folder = Some(crate::cli::path_arg(&arg));
        }
    }
    Some((folder?, out))
}

fn progress(report: &Report, elapsed: Duration) -> String {
    format!(
        "{} s: {} folders, {} items, {} differences\n",
        elapsed.as_secs(),
        report.folders,
        report.items,
        report.different
    )
}

fn text(folder: &Path, report: &Report, elapsed: Duration) -> String {
    let mut s = format!(
        "== arke check listing {}\nfolder: {}\n",
        crate::build_info::VERSION,
        folder.display()
    );
    let _ = writeln!(s, "folders: {}", report.folders);
    let _ = writeln!(s, "items: {}", report.items);
    let _ = writeln!(s, "folders_fell_back: {}", report.fell_back);
    let _ = writeln!(s, "folders_changing: {}", report.changing);
    let _ = writeln!(
        s,
        "folders_skipped: {}",
        report.skipped.values().sum::<u64>()
    );
    for (why, count) in &report.skipped {
        let _ = writeln!(s, "  {why}: {count}");
    }
    let _ = writeln!(s, "differences: {}", report.different);
    for shown in &report.shown {
        let _ = writeln!(s, "  {shown}");
    }
    let hidden = report.different - report.shown.len() as u64;
    if hidden > 0 {
        let _ = writeln!(s, "  and {hidden} more");
    }
    let _ = writeln!(s, "seconds: {:.1}", elapsed.as_secs_f64());
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_and_the_file_are_read_in_any_order() {
        let parse = |args: &[&str]| parse(args.iter().map(OsString::from));
        let folder = PathBuf::from(r"C:\docs");
        let out = PathBuf::from(r"D:\out.txt");
        assert_eq!(parse(&[r"C:\docs"]), Some((folder.clone(), None)));
        for args in [
            [r"C:\docs", "--out", r"D:\out.txt"],
            ["--out", r"D:\out.txt", r"C:\docs"],
        ] {
            assert_eq!(parse(&args), Some((folder.clone(), Some(out.clone()))));
        }
        // `"C:\"` as the command line rules leave it.
        assert_eq!(parse(&["C:\""]), Some((PathBuf::from(r"C:\"), None)));
        assert_eq!(parse(&["--out", r"D:\out.txt"]), None);
        assert_eq!(parse(&[]), None);
    }

    #[test]
    fn the_result_lists_what_was_skipped_and_what_differs() {
        let report = Report {
            folders: 12,
            items: 345,
            fell_back: 1,
            skipped: [
                ("access denied".to_owned(), 2),
                ("online-only".to_owned(), 3),
            ]
            .into(),
            changing: 4,
            different: 60,
            shown: vec![r"C:\docs\a.txt: new: not there; old: File".to_owned(); 50],
        };
        let text = text(Path::new(r"C:\docs"), &report, Duration::from_millis(2340));
        for line in [
            r"folder: C:\docs",
            "folders: 12",
            "items: 345",
            "folders_fell_back: 1",
            "folders_changing: 4",
            "folders_skipped: 5",
            "  access denied: 2",
            "differences: 60",
            r"  C:\docs\a.txt: new: not there; old: File",
            "  and 10 more",
            "seconds: 2.3",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
        assert_eq!(
            progress(&report, Duration::from_secs(5)),
            "5 s: 12 folders, 345 items, 60 differences\n"
        );
    }

    /// A folder the two ways agree on is a success and lands in the file; nothing to compare
    /// isn't one.
    #[test]
    fn the_exit_code_tells_whether_all_is_well() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let (dir, out) = (tmp_dir.path().join("docs"), tmp_dir.path().join("out.txt"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        let run = |folder: PathBuf| {
            let args = [folder.into_os_string(), "--out".into(), out.clone().into()];
            run(args.into_iter())
        };
        assert_eq!(run(dir.clone()), ExitCode::SUCCESS);
        let written = std::fs::read_to_string(&out).unwrap();
        assert!(written.contains("items: 1\n"), "{written}");
        assert_eq!(run(dir.join("missing")), ExitCode::FAILURE);
    }
}
