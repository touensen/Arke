// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the user's own commands (`custom_commands.rs`): the rows of the context menus,
//! the command palette and shortcuts, the form in Settings › Context menu, and settings brought in
//! from a file.

use super::*;
use crate::custom_commands::CustomCommand;
use crate::settings::{Settings, SettingsStore};

fn command(id: &str, name: &str, run: &str) -> CustomCommand {
    CustomCommand {
        id: id.into(),
        name: name.into(),
        run: run.into(),
        ..CustomCommand::default()
    }
}

fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

/// Waits for the `n`th program started, and gives what ran.
fn run_number(cx: &mut VisualTestContext, shell: &FakeShell, n: usize) -> (PathBuf, String) {
    wait_shell_in(cx, "the program to start", || {
        shell.program_runs.lock().len() >= n
    });
    shell.program_runs.lock()[n - 1].clone()
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// A command is in the menus of what it is for, runs the program on the items in their folder,
/// and one about a single item isn't offered on several.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn commands_run_from_the_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![dir("d"), file("a b.txt", 1), file("c.png", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |s| {
        s.commands = vec![
            CustomCommand {
                folders: false,
                types: vec!["txt".into()],
                ..command("1", "Read it", r"C:\Tools\read.exe -f {file}")
            },
            command("2", "Pack them", r"C:\Tools\pack.exe {sources}"),
            CustomCommand {
                files: false,
                folders: false,
                background: true,
                ..command("3", "Prompt here", r"C:\Tools\sh.exe --cd={dir}")
            },
        ];
    });
    let mine = |cx: &mut VisualTestContext, row: Option<usize>| -> Vec<String> {
        right_click(&view, cx, row);
        let labels = menu_labels(&view, cx).expect("the menu is open");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let own = ["Read it", "Pack them", "Prompt here"];
        labels
            .into_iter()
            .filter(|l| own.contains(&l.as_str()))
            .collect()
    };
    // Rows: d, a b.txt, c.png.
    assert_eq!(mine(cx, Some(0)), ["Pack them"]);
    assert_eq!(mine(cx, Some(1)), ["Read it", "Pack them"]);
    assert_eq!(mine(cx, Some(2)), ["Pack them"]);
    assert_eq!(mine(cx, None), ["Prompt here"]);

    let pick = |cx: &mut VisualTestContext, row: Option<usize>, name: &str| {
        right_click(&view, cx, row);
        popup_menus::highlight_row(cx, name);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    };
    pick(cx, Some(1), "Read it");
    assert_eq!(
        run_number(cx, &shell, 1),
        (
            PathBuf::from(r"C:\Tools\read.exe"),
            r#"-f "C:\w\a b.txt""#.to_owned()
        )
    );
    pick(cx, None, "Prompt here");
    assert_eq!(
        run_number(cx, &shell, 2),
        (
            PathBuf::from(r"C:\Tools\sh.exe"),
            r#"--cd="C:\w""#.to_owned()
        )
    );
    assert_eq!(
        *shell.command_dirs.lock(),
        [r"C:\w", r"C:\w"].map(PathBuf::from)
    );

    // Several selected: only what takes several, and all of them.
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(mine(cx, Some(1)), ["Pack them"]);
    pick(cx, Some(1), "Pack them");
    assert_eq!(
        run_number(cx, &shell, 3).1,
        r#""C:\w\d" "C:\w\a b.txt" "C:\w\c.png""#
    );

    // Turned off in the menus as any entry is.
    change(cx, |s| s.menu_hidden.push("cmd:2".into()));
    assert!(mine(cx, Some(0)).is_empty());
}

/// A program that can't be started says so, with the command's name.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_command_that_fails_says_so(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell
        .program_fails
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |s| {
        s.commands = vec![command("1", "Gone", r"C:\gone.exe {file}")];
    });
    right_click(&view, cx, Some(0));
    popup_menus::highlight_row(cx, "Gone");
    cx.simulate_keystrokes("enter");
    run_number(cx, &shell, 1);
    let said = before_mark(&t!("owncmd.failed", name = "Gone", error = MARK));
    wait_until(cx, &view, "the message", |v| {
        v.error.as_ref().is_some_and(|e| e.starts_with(&said))
    });
}

/// The command palette finds a command by its name and runs it on the selection; a shortcut given
/// to it does the same, and goes with it once it is removed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn commands_run_from_the_palette_and_a_shortcut(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    change(cx, |s| {
        s.commands = vec![command("1", "Weigh it", r"C:\Tools\weigh.exe {file}")];
        s.shortcuts
            .insert("cmd:1".into(), vec!["ctrl-alt-w".into()]);
    });
    cx.simulate_keystrokes("home ctrl-shift-p");
    cx.simulate_input("weigh");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    let ran = (
        PathBuf::from(r"C:\Tools\weigh.exe"),
        r#""C:\w\a.txt""#.to_owned(),
    );
    assert_eq!(run_number(cx, &shell, 1), ran);
    cx.simulate_keystrokes("ctrl-alt-w");
    assert_eq!(run_number(cx, &shell, 2), ran);

    change(cx, |s| {
        crate::custom_commands::remove(s, "1");
    });
    assert!(settings(cx).shortcuts.is_empty());
    cx.simulate_keystrokes("ctrl-alt-w");
    cx.run_until_parked();
    assert_eq!(shell.program_runs.lock().len(), 2);
}

/// The form opened at the lower edge of a small window: the page scrolls to all of it, Save too.
#[gpui::test]
fn the_form_opens_with_its_buttons_in_view(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\w");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.context_menu"));
    let add = cx.debug_bounds("owncmd-add").expect("the row to add one");
    let height = (add.bottom() + gpui::px(60.)).max(gpui::px(560.));
    cx.simulate_resize(gpui::size(gpui::px(1000.), height));
    click(cx, "owncmd-add");
    cx.run_until_parked();
    // The page moves in the frame after the one the form was laid out in.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let form = cx.debug_bounds("owncmd-form").expect("the form");
    let save = cx.debug_bounds("owncmd-save").expect("its Save");
    assert!(form.top() > gpui::px(0.), "{form:?}");
    assert!(save.bottom() < height, "{save:?} in {height:?}");
}

/// Settings › Context menu: a command is written in the form, saved with Enter, edited in its
/// row's place, removed and put back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn commands_are_added_edited_and_removed_in_settings(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.context_menu"));

    // Saved with nothing in it: says what is missing, and stays.
    click(cx, "owncmd-add");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("owncmd-problem").is_some());
    assert!(settings(cx).commands.is_empty());

    // The keyboard is on the name; Browse fills the command line, a chip adds to it.
    cx.simulate_input("Shrink");
    shell
        .picks
        .lock()
        .push(Some(PathBuf::from(r"C:\My Tools\shrink.exe")));
    click(cx, "owncmd-browse");
    wait_shell_in(cx, "the file dialog", || shell.picks.lock().is_empty());
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    click(cx, "{dir}");
    // As typed: Enter in the box saves.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let saved = settings(cx).commands;
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(saved[0].name, "Shrink");
    assert_eq!(saved[0].run, r#""C:\My Tools\shrink.exe" {sources} {dir}"#);
    assert!(cx.debug_bounds("owncmd-form").is_none());
    // Its program's icon is read for the row, without a menu shown first, and once.
    let icons_read = || {
        let icons = shell.resource_icons.lock();
        (icons.iter())
            .filter(|(path, ..)| path.ends_with("shrink.exe"))
            .count()
    };
    wait_shell_in(cx, "the program's icon", || icons_read() == 1);

    // A wrong placeholder is said while typing, and isn't saved.
    click(cx, "owncmd-edit Shrink");
    click(cx, "{file}");
    cx.simulate_input("{oops}");
    cx.run_until_parked();
    assert!(cx.debug_bounds("owncmd-problem").is_some());
    click(cx, "owncmd-save");
    assert_eq!(settings(cx).commands, saved);
    // Esc in it cancels, and Settings stays.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("owncmd-form").is_none());
    assert!(cx.debug_bounds("owncmd-add").is_some());

    // What it is for.
    click(cx, "owncmd-edit Shrink");
    click(cx, "owncmd-folders");
    click(cx, "owncmd-save");
    let now = settings(cx).commands;
    assert!(!now[0].folders && now[0].files && now[0].id == saved[0].id);
    assert_eq!(icons_read(), 1, "read again, though it runs the same");

    // Removed with all that is about it, and put back with "Undo".
    let key = now[0].key();
    change(cx, |s| {
        s.shortcuts.insert(key.into(), vec!["ctrl-alt-w".into()]);
        s.menu_layout = vec!["open".into(), key.into(), "copy_path".into()];
        s.menu_hidden = vec![key.into()];
    });
    let before = settings(cx);
    click(cx, "owncmd-remove Shrink");
    let gone = settings(cx);
    assert!(gone.commands.is_empty() && gone.shortcuts.is_empty() && gone.menu_hidden.is_empty());
    assert_eq!(gone.menu_layout, ["open", "copy_path"]);
    click(cx, "owncmd-undo");
    let back = settings(cx);
    assert_eq!(back.commands, before.commands);
    assert_eq!(back.menu_layout, before.menu_layout);
    assert_eq!(back.shortcuts, before.shortcuts);
    assert_eq!(back.menu_hidden, before.menu_hidden);
}

/// Settings brought in from a file: its commands are listed and only added with the button; the
/// ones here stay, and "Undo" takes the added ones away again.
#[gpui::test]
fn imported_commands_wait_for_a_yes(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let from = Settings {
        commands: vec![
            command("1", "Mine", "a {file}"),
            command("9", "Theirs", "b {file}"),
        ],
        show_hidden: true,
        ..Settings::default()
    };
    let path = tmp.path().join("their.json");
    std::fs::write(&path, crate::settings::export_json(&from).unwrap()).unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let mine = command("5", "Mine", "a {file}");
    change(cx, |s| s.commands = vec![mine.clone()]);
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_general"));
    expand_card(cx, &t!("backup.title"));
    settings_page::browse_to_import(cx, &shell, path);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !settings(cx).show_hidden {
        assert!(Instant::now() < deadline, "never imported");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    let mine = vec![mine];
    assert_eq!(settings(cx).commands, mine, "nothing added yet");
    // Only the one that isn't here is offered.
    press_as(cx, "Button", &t!("owncmd.import_add"));
    let names: Vec<String> = settings(cx).commands.into_iter().map(|c| c.name).collect();
    assert_eq!(names, ["Mine", "Theirs"]);
    assert!(cx.debug_bounds("backup-commands").is_none());
    press_as(cx, "Button", &t!("backup.undo"));
    assert_eq!(settings(cx).commands, mine);
}

/// The other settings that run programs wait for a yes as the commands do, and are all shown; one
/// the file has none for is applied, and "Undo" brings back the user's own.
#[gpui::test]
fn imported_programs_wait_for_a_yes(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let programs = |copy: &str, preview: &str, switch: &str, open_with: &[&str]| Settings {
        external_copy: copy.into(),
        external_preview: preview.into(),
        external_preview_switch: switch.into(),
        open_with_extra: open_with.iter().map(PathBuf::from).collect(),
        ..Settings::default()
    };
    let from = Settings {
        show_hidden: true,
        ..programs(
            "",
            "theirs.exe {file}",
            "Go|{file}",
            &["mine.exe", "their.exe"],
        )
    };
    let path = tmp.path().join("their.json");
    std::fs::write(&path, crate::settings::export_json(&from).unwrap()).unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let mine = programs("copy.exe {sources}", "mine.exe {file}", "", &["mine.exe"]);
    change(cx, |s| {
        s.external_copy.clone_from(&mine.external_copy);
        s.external_preview.clone_from(&mine.external_preview);
        s.open_with_extra.clone_from(&mine.open_with_extra);
    });
    let runs = |s: &Settings| {
        (
            s.external_copy.clone(),
            s.external_preview.clone(),
            s.external_preview_switch.clone(),
            s.open_with_extra.clone(),
        )
    };
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_general"));
    expand_card(cx, &t!("backup.title"));
    settings_page::browse_to_import(cx, &shell, path);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !settings(cx).show_hidden {
        assert!(Instant::now() < deadline, "never imported");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    let imported = settings(cx);
    assert!(imported.external_copy.is_empty(), "turned off, as there");
    assert_eq!(
        runs(&Settings {
            external_copy: mine.external_copy.clone(),
            ..imported
        }),
        runs(&mine),
        "nothing of theirs yet"
    );
    press_as(cx, "Button", &t!("owncmd.import_add"));
    assert_eq!(runs(&settings(cx)), runs(&from));
    assert!(cx.debug_bounds("backup-commands").is_none());
    press_as(cx, "Button", &t!("backup.undo"));
    assert_eq!(runs(&settings(cx)), runs(&mine));
}
