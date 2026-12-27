// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for what the context menu holds: Windows' rows Arke has its own of (#702, #735),
//! "New" from the file types Windows registers (#735), packaged apps' commands the classic menu
//! leaves out (#809), blocked ones (#731), the access keys of "New" (M-1), Shift+F10 (M-3) and
//! Delete with the menu open.

use super::*;
use crate::explorer::MenuEntryForTest as E;
use crate::shell::{MenuHandler, NewFill, NewType, NewTypes, ShellMenuEntry};

const TERMINAL: &str = "{9F156763-7844-4DC4-B2B1-901F640F5155}";
const SCANNER: &str = "{325C7BE3-E00C-4943-ADC1-2387FD06E08E}";
const COPILOT: &str = "{CB3B0003-8088-4EDE-8769-8B354AB2FF8C}";
const EVERY_FILE: &str = "{11111111-2222-3333-4444-555555555555}";
/// For every file too, but not in the classic menu.
const LEFT_OUT: &str = "{11111111-2222-3333-4444-66666666666A}";
/// A packaged submenu of the commands its program also adds as rows (Bandizip's, #941).
const REPEATS: &str = "{11111111-2222-3333-4444-77777777777B}";
/// A packaged submenu with more than those rows.
const MORE: &str = "{11111111-2222-3333-4444-88888888888C}";

fn shell_item(id: u32, label: &str, verb: Option<&str>) -> ShellMenuEntry {
    ShellMenuEntry::Item {
        access: None,
        id,
        verb: verb.map(Into::into),
        label: label.into(),
        enabled: true,
        checked: false,
        default: false,
        icon: None,
    }
}

fn shell_submenu(label: &str, children: Vec<ShellMenuEntry>) -> ShellMenuEntry {
    ShellMenuEntry::Submenu {
        access: None,
        label: label.into(),
        enabled: true,
        icon: None,
        children,
        lazy: None,
    }
}

/// The rows under "More options" of the open menu.
#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "the menu type is private to the explorer module"
)]
fn more_options(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map_or_else(Vec::new, |m| m.more_options_labels())
    })
}

/// Waits for the whole Windows menu to be under "More options".
fn wait_whole(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    wait_until(cx, view, "more options read", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().1.is_some())
    });
}

/// The rows of the open menu's "New".
fn new_labels(v: &Explorer) -> Vec<String> {
    let Some(menu) = v.context_menu.open.as_ref() else {
        return Vec::new();
    };
    menu.entries
        .iter()
        .find_map(|e| match e {
            E::Submenu {
                key: Some("new"),
                children,
                ..
            } => Some(
                children
                    .iter()
                    .map(|c| match c {
                        E::Item(i) => i.label.to_string(),
                        E::Submenu { label, .. } => format!("{label} ›"),
                        E::Actions(_) => "[…]".to_owned(),
                        E::Separator => "—".to_owned(),
                    })
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

fn count(rows: &[String], label: &str) -> usize {
    rows.iter().filter(|r| *r == label).count()
}

/// #702, #735: under "More options", Windows' Open in Terminal goes from a folder's menu (Arke
/// has its own), also when it comes as a packaged command read on its own (#809), and so does
/// Windows' "New". Windows' "Open with" goes from a file's menu, which has Arke's "Open with"
/// submenu (#821), and stays elsewhere.
#[gpui::test]
fn windows_rows_arke_has_leave_more_options(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.extra_menu.lock() = vec![
        shell_item(30, "Open in Terminal", Some(TERMINAL)),
        shell_submenu(
            "Open with",
            vec![
                shell_item(32, "Photos", None),
                shell_item(33, "Choose another app", Some("openas")),
            ],
        ),
        shell_submenu(
            "Windows New",
            vec![shell_item(50, "Folder", Some("NewFolder"))],
        ),
    ];
    let background = r"Directory\Background".to_owned();
    *shell.packaged_types.lock() = vec![
        (TERMINAL.into(), vec![background.clone()]),
        (SCANNER.into(), vec![background]),
    ];
    shell.extensions.lock().extend([
        (
            MenuHandler::command(TERMINAL),
            vec![shell_item(1, "Open in Terminal", Some(TERMINAL))],
        ),
        (
            MenuHandler::command(SCANNER),
            vec![shell_item(1, "Scan with the scanner", Some(SCANNER))],
        ),
    ]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));

    // A folder's empty space: Arke has Open in Terminal and New.
    right_click(&view, cx, None);
    wait_whole(&view, cx);
    wait_until(cx, &view, "both packaged commands", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.parts_read() == 2)
    });
    let rows = more_options(&view, cx);
    assert_eq!(count(&rows, "Scan with the scanner"), 1, "{rows:?}");
    assert_eq!(count(&rows, "Open in Terminal"), 0, "{rows:?}");
    assert_eq!(count(&rows, "Windows New ›"), 0, "{rows:?}");
    assert_eq!(count(&rows, "Open with ›"), 1, "{rows:?}");
    cx.simulate_keystrokes("escape");

    // A file: Arke's "Open with" submenu takes the place of Windows'.
    right_click(&view, cx, Some(0));
    wait_whole(&view, cx);
    let rows = more_options(&view, cx);
    assert_eq!(count(&rows, "Open with ›"), 0, "{rows:?}");
    assert_eq!(count(&rows, "Open in Terminal"), 1, "{rows:?}");
}

/// What the fake registry has for "New": a zip's bytes, Word's template, the text document, and
/// the shortcut's wizard.
fn registered() -> NewTypes {
    let kind = |ext: &str, label: &str, fill: NewFill| NewType {
        ext: ext.into(),
        label: label.into(),
        item_name: None,
        fill,
        rename: true,
        icon: None,
    };
    NewTypes {
        types: vec![
            kind(
                ".zip",
                "Compressed (zipped) Folder",
                NewFill::Data(vec![0x50, 0x4b, 5, 6]),
            ),
            kind(
                ".docx",
                "Microsoft Word Document",
                NewFill::Template(PathBuf::from(r"C:\Windows\ShellNew\w.docx")),
            ),
            kind(".txt", "Text Document", NewFill::Empty),
        ],
        shortcut: Some(NewType {
            ext: ".lnk".into(),
            label: "Shortcut".into(),
            item_name: Some("New Shortcut".into()),
            fill: NewFill::Command("rundll32.exe appwiz.cpl,NewLinkHere %1".into()),
            rename: false,
            icon: None,
        }),
    }
}

/// #735: a folder's "New" lists Folder, Shortcut and the file types Windows registers, read in
/// the background once and kept. A type's file is made by Arke, given its template once it is
/// there, and renamed; the shortcut is given to its wizard and not renamed.
#[gpui::test]
fn new_lists_the_file_types_windows_registers(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir = Path::new(r"C:\n");
    fs.insert_dir(dir, vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.new_types.lock() = registered();
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\n");
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    wait_watcher(&fs, dir);

    let all = [
        t!("menu.new_sub_folder").into_owned(),
        t!("menu.new_shortcut").into_owned(),
        "—".to_owned(),
        "Compressed (zipped) Folder".to_owned(),
        "Microsoft Word Document".to_owned(),
        "Text Document".to_owned(),
    ];
    // The first menu asks for them and takes them as they come.
    right_click(&view, cx, None);
    wait_until(cx, &view, "the open menu lists them", |v| {
        new_labels(v) == all
    });
    assert_eq!(shell.new_types_read.load(Ordering::Relaxed), 1);

    run_command(&view, cx, MenuCommand::NewOfType(1));
    let word = format!(
        "{}.docx",
        t!("ops.new_file_of_type", kind = "Microsoft Word Document")
    );
    let word = word.as_str();
    wait_until(cx, &view, "the new document is renamed", |v| {
        v.renaming.as_ref().is_some_and(|r| &*r.name == word)
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: dir.to_path_buf(),
            name: word.to_owned(),
        }]
    );
    assert_eq!(
        *shell.filled.lock(),
        [(
            dir.join(word),
            NewFill::Template(PathBuf::from(r"C:\Windows\ShellNew\w.docx"))
        )]
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // The next menu lists them at once, without reading them again.
    right_click(&view, cx, None);
    assert_eq!(view.update(cx, |v, _| new_labels(v)), all);
    run_command(&view, cx, MenuCommand::NewShortcut);
    wait_shell_in(cx, "the shortcut is given to its wizard", || {
        shell.filled.lock().len() == 2
    });
    let shortcut = dir.join("New Shortcut.lnk");
    assert_eq!(
        shell.filled.lock()[1],
        (
            shortcut,
            NewFill::Command("rundll32.exe appwiz.cpl,NewLinkHere %1".into())
        )
    );
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.renaming.is_none()),
        "the wizard names the shortcut"
    );
    assert_eq!(shell.new_types_read.load(Ordering::Relaxed), 1);
}

/// M-1: in a folder's "New", F makes a folder and S a shortcut, as in File Explorer; W opens
/// "New".
#[gpui::test]
fn new_takes_file_explorers_letters(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir = Path::new(r"C:\k");
    fs.insert_dir(dir, vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.new_types.lock() = registered();
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    wait_watcher(&fs, dir);
    // The types read once, so the menu has Shortcut.
    let shortcut = t!("menu.new_shortcut").into_owned();
    right_click(&view, cx, None);
    wait_until(cx, &view, "the types are read", |v| {
        new_labels(v).contains(&shortcut)
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // From the keyboard, nothing selected: the folder's menu.
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("w");
    cx.simulate_keystrokes("s");
    wait_shell_in(cx, "a shortcut", || !shell.ops().is_empty());
    assert!(matches!(
        &shell.ops()[0],
        FileOp::NewFile { name, .. } if name == "New Shortcut.lnk"
    ));
    cx.run_until_parked();

    // The new shortcut is selected now: the folder's menu with the mouse, its keys the same.
    right_click(&view, cx, None);
    cx.simulate_keystrokes("w");
    cx.simulate_keystrokes("f");
    wait_shell_in(cx, "a folder", || shell.ops().len() == 2);
    assert!(matches!(&shell.ops()[1], FileOp::NewFolder { .. }));
}

/// M-3: Shift+F10 is the menu's own key, so it reads the plain Windows menu, as File Explorer's
/// does; Shift+Menu, like a right click with Shift held, the extended one.
#[gpui::test]
fn shift_f10_reads_the_plain_windows_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    wait_until(cx, &view, "load", loaded(r"C:\t"));

    // Shift is held for the key, as a user's hand holds it.
    cx.simulate_modifiers_change(gpui::Modifiers::shift());
    cx.simulate_keystrokes("shift-f10");
    wait_shell("plain menu", || shell.menu_extended.lock().len() == 1);
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("shift-menu");
    wait_shell("extended menu", || shell.menu_extended.lock().len() == 2);
    assert_eq!(*shell.menu_extended.lock(), [false, true]);
    assert!(view.update(cx, |v, _| v.context_menu.open.is_some()));
}

/// #845: with the menu open, Delete and Shift+Delete do nothing, as in File Explorer; the
/// menu's own D still deletes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn delete_does_nothing_while_the_menu_is_open(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));

    right_click(&view, cx, Some(0));
    cx.simulate_keystrokes("delete");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-delete");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "{:?}", shell.ops());
    assert!(view.update(cx, |v, _| v.confirm_title().is_none()));
    assert!(view.update(cx, |v, _| v.context_menu.open.is_some()));

    cx.simulate_keystrokes("d");
    wait_shell_in(cx, "deleted with D", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\d\a.txt")],
            recycle: true,
        }]
    );
}

/// #2428: an open menu has the keyboard, as a Windows menu does: no shortcut reaches the list or
/// the window behind it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shortcuts_do_nothing_while_the_menu_is_open(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    let mode = view.update(cx, |v, _| v.view_mode);

    right_click(&view, cx, Some(0));
    cx.simulate_keystrokes("f2 ctrl-shift-n ctrl-a ctrl-x ctrl-v ctrl-shift-2 f5 backspace");
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert!(v.renaming.is_none(), "no name box");
        assert_eq!(selected_names(v), ["a.txt"]);
        assert_eq!(v.view_mode, mode);
        assert!(v.context_menu.open.is_some(), "the menu stays");
    });
    assert!(shell.ops().is_empty(), "{:?}", shell.ops());

    // Closed, the list has its keys back.
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("f2");
    assert!(view.update(cx, |v, _| v.renaming.is_some()));
}

/// #809, #731: a packaged app's command the classic menu leaves out (a scanner registered for
/// `.txt`) comes under "More options" once, beside the whole menu, and runs in its own menu; one
/// the classic menu has too (Terminal) isn't doubled; one registered only for every file (`*`)
/// isn't read on its own when the classic menu brings it, so the menu costs no more, and comes
/// once when it doesn't (Bitdefender's); one blocked for File Explorer (Copilot) is neither read
/// nor shown, from either source.
#[gpui::test]
fn packaged_commands_come_once_and_blocked_ones_stay_out(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.extra_menu.lock() = vec![
        shell_item(40, "Open in Terminal", Some(TERMINAL)),
        shell_item(41, "Ask Copilot", Some(COPILOT)),
        shell_item(42, "For every file", Some(EVERY_FILE)),
    ];
    // As the registry may have it: no braces, lower case.
    *shell.blocked_extensions.lock() = vec![COPILOT.trim_matches(['{', '}']).to_lowercase()];
    *shell.packaged_types.lock() = vec![
        (SCANNER.into(), vec![".txt".into()]),
        (TERMINAL.into(), vec![".txt".into(), "Directory".into()]),
        (COPILOT.into(), vec![".txt".into()]),
        (EVERY_FILE.into(), vec!["*".into()]),
        (LEFT_OUT.into(), vec!["*".into(), "Directory".into()]),
    ];
    shell.extensions.lock().extend([
        (
            MenuHandler::command(SCANNER),
            vec![shell_item(1, "Scan with the scanner", Some(SCANNER))],
        ),
        (
            MenuHandler::command(TERMINAL),
            vec![shell_item(1, "Open in Terminal", Some(TERMINAL))],
        ),
        (
            MenuHandler::command(COPILOT),
            vec![shell_item(1, "Ask Copilot", Some(COPILOT))],
        ),
        (
            MenuHandler::command(EVERY_FILE),
            vec![shell_item(1, "For every file", Some(EVERY_FILE))],
        ),
        (
            MenuHandler::command(LEFT_OUT),
            vec![shell_item(1, "Left out", Some(LEFT_OUT))],
        ),
    ]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));

    right_click(&view, cx, Some(0));
    wait_whole(&view, cx);
    wait_until(cx, &view, "the scanner's command", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.more_options_command("Scan with the scanner").is_some())
    });
    wait_until(cx, &view, "the command left out", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.more_options_command("Left out").is_some())
    });
    // Terminal's read on its own too, then left out as the whole menu has it.
    wait_shell_in(cx, "terminal read", || {
        shell.extensions_read.lock().contains(&TERMINAL.to_owned())
    });
    let rows = more_options(&view, cx);
    assert_eq!(count(&rows, "Scan with the scanner"), 1, "{rows:?}");
    assert_eq!(count(&rows, "Open in Terminal"), 1, "{rows:?}");
    assert_eq!(count(&rows, "Ask Copilot"), 0, "{rows:?}");
    assert!(!shell.extensions_read.lock().contains(&COPILOT.to_owned()));
    assert!(
        !shell
            .extensions_read
            .lock()
            .contains(&EVERY_FILE.to_owned())
    );
    assert_eq!(count(&rows, "For every file"), 1, "{rows:?}");
    assert_eq!(count(&rows, "Left out"), 1, "{rows:?}");

    let scan = view
        .update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .and_then(|m| m.more_options_command("Scan with the scanner"))
        })
        .expect("the row");
    run_command(&view, cx, scan);
    wait_shell("ran in its own menu", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(100, 1)]);
}

/// #941: Bandizip adds its commands as rows and, as a packaged app, as a submenu of them too.
/// The whole menu's copy of that submenu stays out, but the first menu after Arke starts also
/// reads the packaged command on its own, and that copy came at the bottom, beside the rows it
/// repeats. It stays out too. A packaged submenu with more than the rows still comes.
#[gpui::test]
fn a_packaged_submenu_that_only_repeats_rows_stays_out(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\z", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let rows = || {
        vec![
            shell_item(60, "Extract here", None),
            shell_item(61, "Extract to folder", None),
        ]
    };
    let mut whole = rows();
    whole.push(shell_submenu("Bandizip", rows()));
    *shell.extra_menu.lock() = whole;
    *shell.packaged_types.lock() = vec![
        (REPEATS.into(), vec![".txt".into()]),
        (MORE.into(), vec![".txt".into()]),
    ];
    let mut more = rows();
    more.push(shell_item(62, "Test archive", None));
    shell.extensions.lock().extend([
        (
            MenuHandler::command(REPEATS),
            vec![shell_submenu("Bandizip", rows())],
        ),
        (
            MenuHandler::command(MORE),
            vec![shell_submenu("Other tool", more)],
        ),
    ]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\z");
    wait_until(cx, &view, "load", loaded(r"C:\z"));

    right_click(&view, cx, Some(0));
    wait_whole(&view, cx);
    wait_until(cx, &view, "both packaged commands read", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.parts_read() >= 2)
    });
    let rows = more_options(&view, cx);
    assert_eq!(count(&rows, "Bandizip ›"), 0, "{rows:?}");
    assert_eq!(count(&rows, "Extract here"), 1, "{rows:?}");
    assert_eq!(count(&rows, "Other tool ›"), 1, "{rows:?}");
}
