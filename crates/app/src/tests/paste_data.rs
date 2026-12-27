// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for Paste with no files on the clipboard (#675): a picture becomes a `.png` and
//! text a UTF-8 `.txt` in the folder shown.

use super::*;
use crate::shell::{ClipboardData, NewFill};

/// The local time every test in this file pastes at: 2026-12-06 15:30:12.
const NOW: [u16; 6] = [2026, 12, 6, 15, 30, 12];

/// A folder `C:\p` holding `have`, shown, with the clock set and file operations reaching the
/// fake file system.
fn open_folder(
    cx: &mut TestAppContext,
    have: Vec<Entry>,
) -> (Arc<FakeShell>, Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", have);
    // A file the clipboard lists: there, so pasting it copies it (one not there takes the
    // clipboard's data object, #678).
    fs.insert_dir(
        r"C:\other",
        vec![Entry::new("x.txt", EntryKind::File, 1, None, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    *shell.clock.lock() = Some(NOW);
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    (shell, view, cx)
}

/// What the fake shell was asked to fill new files with.
fn filled(shell: &FakeShell) -> Vec<(PathBuf, NewFill)> {
    shell.filled.lock().clone()
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_picture_is_pasted_as_a_png_and_selected(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![file("a.txt", 1)]);
    let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
    *shell.data_clipboard.lock() = Some(ClipboardData::Png(png.clone()));
    assert!(shell.clipboard_can_paste(), "Paste is offered");

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the picture is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.png".to_string())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\p"),
            name: "Pasted 2026-12-06 153012.png".into(),
        }]
    );
    assert_eq!(
        filled(&shell),
        [(
            PathBuf::from(r"C:\p\Pasted 2026-12-06 153012.png"),
            NewFill::Data(png)
        )]
    );
    wait_until(cx, &view, "it is selected", |v| {
        selected_names(v) == ["Pasted 2026-12-06 153012.png"]
    });
}

#[gpui::test]
fn a_bitmap_is_pasted_as_a_png(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    // A 1 x 1 pixel 24-bit bitmap.
    let mut dib = Vec::new();
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&1i32.to_le_bytes());
    dib.extend_from_slice(&1i32.to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&24u16.to_le_bytes());
    dib.extend_from_slice(&[0; 24]);
    dib.extend_from_slice(&[0, 0, 255, 0]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Dib(dib));

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the picture is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.png".to_string())
    });
    let written = filled(&shell);
    let [(_, NewFill::Data(bytes))] = written.as_slice() else {
        panic!("one file filled with bytes, got {written:?}");
    };
    let pixel = arke_core::thumbs::load_any_image(bytes)
        .expect("what was written is a PNG")
        .to_rgba8();
    assert_eq!(pixel.get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn text_is_pasted_as_a_utf8_txt(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("héllo 世界".into()));
    assert!(!shell.clipboard_has_files(), "only text is on it");
    assert!(shell.clipboard_can_paste(), "Paste is offered");

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the text file is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.txt".to_string())
    });
    assert_eq!(
        filled(&shell),
        [(
            PathBuf::from(r"C:\p\Pasted 2026-12-06 153012.txt"),
            NewFill::Data("héllo 世界".as_bytes().to_vec())
        )]
    );
    wait_until(cx, &view, "it is selected", |v| {
        selected_names(v) == ["Pasted 2026-12-06 153012.txt"]
    });
}

#[gpui::test]
fn a_taken_name_is_numbered(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(
        cx,
        vec![
            file("Pasted 2026-12-06 153012.txt", 1),
            file("Pasted 2026-12-06 153012 (2).txt", 1),
        ],
    );
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("again".into()));

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the numbered file is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012 (3).txt".to_string())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\p"),
            name: "Pasted 2026-12-06 153012 (3).txt".into(),
        }]
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_on_the_clipboard_still_paste_files(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    // Files and text together, as some programs copy them: the files win.
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("a path".into()));
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\other\x.txt")],
            cut: false,
        },
        1,
    ));

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the copy runs", |_| !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\other\x.txt")],
            dest: PathBuf::from(r"C:\p"),
        }]
    );
    assert!(filled(&shell).is_empty(), "no pasted file was made");
}

/// Pasted from a folder's own menu, the file is made in that folder, under a name free there, and
/// its content goes into that same file.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folders_menu_pastes_data_into_that_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("sub")]);
    fs.insert_dir(r"C:\p\sub", vec![file("Pasted 2026-12-06 153012.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.clock.lock() = Some(NOW);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("x".into()));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::PasteInto);
    wait_until(cx, &view, "pasted", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    let name = "Pasted 2026-12-06 153012 (2).txt";
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\p\sub"),
            name: name.into(),
        }]
    );
    assert_eq!(
        filled(&shell),
        [(
            Path::new(r"C:\p\sub").join(name),
            NewFill::Data(b"x".to_vec())
        )]
    );
}

#[gpui::test]
fn an_empty_clipboard_offers_no_paste_and_makes_nothing(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    assert!(!shell.clipboard_can_paste());
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    // The paste runs as before (and says there is nothing to paste); no file is made for it.
    assert!(filled(&shell).is_empty(), "no pasted file");
    assert!(
        !shell
            .ops()
            .iter()
            .any(|op| matches!(op, FileOp::NewFile { .. })),
        "{:?}",
        shell.ops()
    );
    let _ = view;
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn undo_removes_the_pasted_file(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("x".into()));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the text file is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.txt".to_string())
    });
    wait_until(cx, &view, "it can be undone", |v| v.running.count() == 0);
    cx.simulate_keystrokes("ctrl-z");
    wait_shell("the undo ran", || !shell.undone.lock().is_empty());
    assert_eq!(
        shell.undone.lock().as_slice(),
        [crate::shell::Undo::Remove(vec![PathBuf::from(
            r"C:\p\Pasted 2026-12-06 153012.txt"
        )])]
    );
}
