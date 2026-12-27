// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: opening a multi-selection hands the files to the shell in one call (#747), and
//! the pure grouping behind it.

use super::*;
use crate::shell::{open_groups, runs_itself};

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

/// The file type's handler, by extension, as the stand-in for the Shell's program lookup.
fn by_extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_string_lossy().to_lowercase())
}

#[test]
fn files_with_one_program_in_one_folder_form_one_group() {
    let groups = open_groups(
        &paths(&[r"C:\v\a.mp4", r"C:\v\b.MP4", r"C:\v\c.mp4"]),
        by_extension,
    );
    assert_eq!(
        groups,
        [paths(&[r"C:\v\a.mp4", r"C:\v\b.MP4", r"C:\v\c.mp4"])]
    );
}

#[test]
fn different_programs_make_different_groups_in_first_seen_order() {
    let groups = open_groups(
        &paths(&[
            r"C:\v\a.mp4",
            r"C:\v\doc.pdf",
            r"C:\v\b.mp4",
            r"C:\v\other.pdf",
        ]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a.mp4", r"C:\v\b.mp4"]),
            paths(&[r"C:\v\doc.pdf", r"C:\v\other.pdf"]),
        ]
    );
}

/// #1979: search results from many folders that open with one program go to it in one call, as
/// File Explorer hands them over, not one call per folder.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_in_different_folders_with_one_program_form_one_group() {
    let groups = open_groups(
        &paths(&[
            r"C:\v\1\a.mp4",
            r"C:\v\2\b.mp4",
            r"C:\v\2\doc.pdf",
            r"C:\w\c.MP4",
            r"D:\other.pdf",
        ]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\1\a.mp4", r"C:\v\2\b.mp4", r"C:\w\c.MP4"]),
            paths(&[r"C:\v\2\doc.pdf", r"D:\other.pdf"]),
        ]
    );
}

/// With the folder in the key, each folder's files are a group of their own: what a program that
/// can't take several folders at once gets, and what Windows falls back to when files from
/// several folders couldn't go together (#1979).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_folder_in_the_key_keeps_folders_apart() {
    let by_folder_and_program = |path: &Path| {
        let program = by_extension(path)?;
        Some((path.parent().map(Path::to_path_buf), program))
    };
    let groups = open_groups(
        &paths(&[r"C:\v\a.mp4", r"C:\w\b.mp4", r"C:\v\c.mp4", r"C:\w\d.mp4"]),
        by_folder_and_program,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a.mp4", r"C:\v\c.mp4"]),
            paths(&[r"C:\w\b.mp4", r"C:\w\d.mp4"]),
        ]
    );
}

/// The fallback splits a group by folder alone, in the group's order.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_group_splits_by_folder_in_its_order() {
    let group = paths(&[r"C:\w\b.mp4", r"C:\v\a.mp4", r"C:\w\d.mp4"]);
    let folders = open_groups(&group, |p| p.parent().map(Path::to_path_buf));
    assert_eq!(
        folders,
        [
            paths(&[r"C:\w\b.mp4", r"C:\w\d.mp4"]),
            paths(&[r"C:\v\a.mp4"]),
        ]
    );
}

#[test]
fn files_without_a_program_open_alone() {
    let groups = open_groups(
        &paths(&[r"C:\v\a", r"C:\v\b", r"C:\v\c.mp4", r"C:\v\d.mp4"]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a"]),
            paths(&[r"C:\v\b"]),
            paths(&[r"C:\v\c.mp4", r"C:\v\d.mp4"]),
        ]
    );
}

#[test]
fn nothing_gives_no_groups() {
    assert!(open_groups(&[], by_extension).is_empty());
}

#[test]
fn programs_and_shortcuts_are_never_opened_together() {
    for name in [
        r"C:\a\x.exe",
        r"C:\a\x.BAT",
        r"C:\a\x.lnk",
        r"C:\a\x.msi",
        r"C:\a\x.ps1",
        r"C:\a\noextension",
    ] {
        assert!(runs_itself(Path::new(name)), "{name}");
    }
    for name in [r"C:\a\x.mp4", r"C:\a\x.pdf", r"C:\a\x.txt", r"C:\a\x.jpg"] {
        assert!(!runs_itself(Path::new(name)), "{name}");
    }
}

fn three_videos() -> (Arc<FakeFs>, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\v",
        vec![file("a.mp4", 1), file("b.mp4", 1), file("c.mp4", 1)],
    );
    (fs, Arc::new(FakeShell::default()))
}

fn select_three(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    view.update(cx, |v, cx| {
        v.selection
            .select_names(["a.mp4".into(), "b.mp4".into(), "c.mp4".into()]);
        cx.notify();
    });
}

fn the_one_call() -> Vec<PathBuf> {
    paths(&[r"C:\v\a.mp4", r"C:\v\b.mp4", r"C:\v\c.mp4"])
}

/// Menu > Open on three selected files: one call to the shell with all three.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn menu_open_hands_all_selected_files_over_at_once(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    select_three(&view, cx);

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::Open);
    wait_shell_in(cx, "opened", || !shell.opened_batches.lock().is_empty());
    assert_eq!(*shell.opened_batches.lock(), [the_one_call()]);
}

/// Enter on three selected files does the same.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_opens_all_selected_files_at_once(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    select_three(&view, cx);

    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "opened", || !shell.opened_batches.lock().is_empty());
    assert_eq!(*shell.opened_batches.lock(), [the_one_call()]);
}

/// One file keeps the way it always opened: `open`, with the view's order, no batch.
#[gpui::test]
fn one_file_still_opens_on_its_own(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));

    cx.simulate_keystrokes("down enter");
    wait_shell_in(cx, "opened", || !shell.opened.lock().is_empty());
    assert_eq!(shell.opened.lock().len(), 1);
    assert!(shell.opened_batches.lock().is_empty());
}
