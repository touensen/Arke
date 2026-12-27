// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the context menu: its items, Open with and shell commands.

use super::*;

/// Background menu: "New text document" picks a unique name (number before the extension) and
/// starts renaming. "Show more options" reads this folder's background menu.
#[gpui::test]
fn background_menu_new_text_file_and_more_options(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\t");
    let text_doc = t!("ops.new_text_file_name").into_owned();
    let second = format!("{text_doc} (2).txt");
    fs.insert_dir(dir_path, vec![file(&format!("{text_doc}.txt"), 0)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    wait_watcher(&fs, dir_path);

    right_click(&view, cx, None);
    let labels = menu_labels(&view, cx).unwrap();
    // New folder and New text document are in "New", at the top (#190).
    assert_eq!(labels[0], format!("{} ›", t!("menu.new")));
    super::popup_menus::highlight_row(cx, &t!("menu.new"));
    cx.simulate_keystrokes("right");
    assert_eq!(
        view.update(cx, |v, _| v
            .context_menu
            .open
            .as_ref()
            .map(|m| m.labels_at(1))),
        // No file types registered for "New" in the fake: Folder and Arke's own text document.
        Some(vec![
            t!("menu.new_sub_folder").into_owned(),
            "—".to_owned(),
            t!("menu.new_text_file").into_owned()
        ])
    );
    assert_eq!(
        view.update(cx, |v, _| v
            .context_menu
            .open
            .as_ref()
            .and_then(|m| m.shortcut_at(1, 0))),
        Some("Ctrl+Shift+N"),
        "the shortcut stays on New folder"
    );
    cx.simulate_keystrokes("left");
    let more_options = format!("{} ›", t!("menu.more_options"));
    assert_eq!(labels.last(), Some(&more_options));
    wait_shell("background menu", || {
        !shell.background_menus.lock().is_empty()
    });
    assert_eq!(shell.background_menus.lock()[0], [PathBuf::from(r"C:\t")]);

    run_command(&view, cx, MenuCommand::NewTextFile);
    wait_until(cx, &view, "new file appears in rename mode", |v| {
        v.renaming
            .as_ref()
            .is_some_and(|r| &*r.name == second.as_str())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\t"),
            name: second.clone(),
        }]
    );
}

/// Shortcuts to folders open inside Arke; shortcuts to files go to the default app. The menu has
/// "Open file location" (select the target in its folder) and "Open with...".
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows shortcuts")]
fn shortcuts_to_folders_open_inside_arke(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("app.lnk", 1), file("Work.lnk", 1)]);
    fs.insert_dir(r"C:\target", vec![file("doc.txt", 1)]);
    fs.insert_dir(r"C:\apps", vec![file("a.exe", 1), file("tool.exe", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().extend([
        (
            PathBuf::from(r"C:\s\Work.lnk"),
            PathBuf::from(r"C:\target"),
            true,
        ),
        (
            PathBuf::from(r"C:\s\app.lnk"),
            PathBuf::from(r"C:\apps\tool.exe"),
            false,
        ),
    ]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));

    right_click(&view, cx, Some(1));
    run_command(&view, cx, MenuCommand::Open);
    wait_until(cx, &view, "shortcut target folder", loaded(r"C:\target"));
    assert!(
        shell.opened.lock().is_empty(),
        "folder shortcuts should not go to Windows"
    );

    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back", loaded(r"C:\s"));
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("menu.open_file_location").into_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&format!("{} ›", t!("menu.open_with_menu"))),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::Open);
    wait_shell("file shortcut opened with the default app", || {
        !shell.opened.lock().is_empty()
    });
    assert_eq!(*shell.opened.lock(), [PathBuf::from(r"C:\s\app.lnk")]);

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::OpenFileLocation);
    wait_until(cx, &view, "folder containing the target", |v| {
        loaded(r"C:\apps")(v) && selected_names(v) == ["tool.exe"]
    });
}

/// "Open with" › "Choose another app" hands the one selected file to Windows' "Choose another
/// app" dialog (the one with "Always") off the UI thread. Folders and multi-selections don't
/// offer "Open with".
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn open_with_opens_choose_another_app_for_one_file(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![dir("docs"), file("a.log", 1), file("b.log", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    // Order: docs, a.log, b.log.
    let choose = format!("{} ›", t!("menu.open_with_menu"));

    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).expect("menu should be open");
    assert!(labels.contains(&choose), "{labels:?}");
    run_command(&view, cx, MenuCommand::ChooseApp);
    wait_shell("choose another app", || !shell.chose_app.lock().is_empty());
    assert_eq!(*shell.chose_app.lock(), [PathBuf::from(r"C:\w\a.log")]);
    assert!(
        shell.opened.lock().is_empty(),
        "the file should not also open with its current app"
    );

    cx.simulate_keystrokes("escape");
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).expect("menu should be open");
    assert!(!labels.contains(&choose), "folders: {labels:?}");

    cx.simulate_keystrokes("escape home down shift-down");
    right_click(&view, cx, Some(2));
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.log", "b.log"]
    );
    let labels = menu_labels(&view, cx).expect("menu should be open");
    assert!(!labels.contains(&choose), "several files: {labels:?}");
    assert_eq!(shell.chose_app.lock().len(), 1);
}

/// The layout the first change to a kind of menu starts from draws its menus as they are built: a
/// plain file's, an archive's, a picture's, a settings backup's, several files', and one in a
/// cloud folder, whose own two rows have a line below them that the others haven't (#1431).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn each_files_menu_is_as_built_with_the_layout_stored(cx: &mut TestAppContext) {
    use crate::explorer::{MenuKind, menu_built_layout};
    use crate::settings::SettingsStore;
    let files = || ["a.txt", "b.zip", "c.png", "d.json"].map(|name| file(name, 1));
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\od", files().to_vec());
    fs.insert_dir(r"C:\plain", files().to_vec());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "OneDrive".into(),
        path: PathBuf::from(r"C:\od"),
        kind: PlaceKind::Cloud,
    });
    let (view, cx) = setup(cx, fs, shell, r"C:\od");
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\od")(v) && v.places.len() > 1
    });
    let menu = |cx: &mut VisualTestContext, row: usize, layout: Vec<String>| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(|st| st.menu_layout = layout, cx);
            });
        });
        right_click(&view, cx, Some(row));
        let labels = menu_labels(&view, cx).expect("the menu is open");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        labels
    };
    let same = |cx: &mut VisualTestContext, kind: MenuKind, row: usize| {
        let built = menu(cx, row, Vec::new());
        let layout = menu_built_layout(kind, &[], &[]);
        let layout = layout.iter().map(crate::menu_layout::Token::text).collect();
        assert_eq!(menu(cx, row, layout), built, "{kind:?}, row {row}");
        built
    };
    let after = |labels: &[String], key: &str| {
        let label = t!(key).into_owned();
        let at = labels.iter().position(|l| *l == label).expect("the row");
        labels[at + 1].clone()
    };

    let cloud = same(cx, MenuKind::File, 0);
    assert_eq!(after(&cloud, "menu.free_up_space"), "—", "{cloud:?}");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "plain folder", loaded(r"C:\plain"));
    let plain = same(cx, MenuKind::File, 0);
    let below_shelf = after(&plain, "menu.add_to_shelf");
    assert_eq!(below_shelf, t!("menu.copy_path"), "{plain:?}");
    for row in 1..4 {
        same(cx, MenuKind::File, row);
    }
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 4);
    same(cx, MenuKind::Several, 0);
}

/// In cloud folders like OneDrive the menu offers "Always keep on this device" (checked when all
/// are kept, click again to undo) and "Free up space", run in the background. Not shown outside
/// cloud folders.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cloud_folders_offer_keep_and_free_up_space(cx: &mut TestAppContext) {
    use crate::shell::CloudPin;
    const PINNED: u32 = 0x8_0000;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\od",
        vec![
            file("a.txt", 1),
            Entry::new("b.txt", EntryKind::File, 1, None, PINNED),
        ],
    );
    fs.insert_dir(r"C:\plain", vec![file("c.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "OneDrive".into(),
        path: PathBuf::from(r"C:\od"),
        kind: PlaceKind::Cloud,
    });
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\od");
    wait_until(cx, &view, "load", |v| {
        loaded(r"C:\od")(v) && v.places.len() > 1
    });

    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("menu.keep_on_device").into_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&t!("menu.free_up_space").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::FreeUpSpace);
    wait_shell("free up space", || !shell.cloud_pins.lock().is_empty());
    assert_eq!(
        shell.cloud_pins.lock()[0],
        (vec![PathBuf::from(r"C:\od\a.txt")], CloudPin::Free)
    );

    // Already kept: checked, clicking again undoes it.
    right_click(&view, cx, Some(1));
    let checked = view.update(cx, |v, _| {
        v.context_menu.open.as_ref().unwrap().checked_labels()
    });
    assert_eq!(checked, [t!("menu.keep_on_device").into_owned()]);
    run_command(&view, cx, MenuCommand::KeepOnDevice);
    wait_shell("stop keeping on device", || {
        shell.cloud_pins.lock().len() == 2
    });
    assert_eq!(
        shell.cloud_pins.lock()[1],
        (vec![PathBuf::from(r"C:\od\b.txt")], CloudPin::Default)
    );

    cx.simulate_keystrokes("escape");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "plain folder", loaded(r"C:\plain"));
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        !labels.contains(&t!("menu.free_up_space").into_owned()),
        "{labels:?}"
    );
}

/// Pinned Windows commands (including ones from submenus) appear right above "Show more options"
/// and still run in the background. Unpinning removes them from an open menu immediately.
#[gpui::test]
fn pinned_shell_commands_show_in_the_main_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.menu_pinned = vec![
                        "Send to › Desktop".into(),
                        "Missing".into(),
                        "Compress with 7-Zip".into(),
                    ];
                },
                cx,
            );
        });
    });
    right_click(&view, cx, Some(0));
    wait_until(cx, &view, "more options loaded", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.shell_state().0)
    });
    let more_options = format!("{} ›", t!("menu.more_options"));
    let labels = menu_labels(&view, cx).unwrap();
    let more = labels.iter().position(|l| *l == more_options).unwrap();
    assert_eq!(
        &labels[more - 3..more],
        ["—", "Desktop", "Compress with 7-Zip"],
        "{labels:?}"
    );
    let session = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().shell_state().1
        })
        .unwrap();

    view.update(cx, |v, cx| v.toggle_shell_pin("Send to › Desktop", cx));
    let labels = menu_labels(&view, cx).unwrap();
    let more = labels.iter().position(|l| *l == more_options).unwrap();
    assert_eq!(
        &labels[more - 2..more],
        ["—", "Compress with 7-Zip"],
        "{labels:?}"
    );
    assert_eq!(
        cx.update(|_, cx| crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .menu_pinned
            .clone()),
        ["Missing", "Compress with 7-Zip"]
    );
    // The "Show more options" submenu is still complete and opens.
    cx.simulate_keystrokes("up right");
    assert_eq!(
        view.update(cx, |v, _| v
            .context_menu
            .open
            .as_ref()
            .map(|m| m.labels_at(1))),
        Some(vec![
            "Compress with 7-Zip".to_owned(),
            "—".to_owned(),
            "Send to ›".to_owned()
        ])
    );
    cx.simulate_keystrokes("left up enter");
    wait_shell("run pinned command", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(session, 1)]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
#[expect(
    clippy::too_many_lines,
    clippy::redundant_closure_for_method_calls,
    reason = "one scenario end to end; menu labels come through a closure over a private type"
)]
fn context_menu_items_selection_and_keyboard(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![
            dir("docs"),
            file("a.txt", 1),
            file("b.txt", 1),
            file("pack.zip", 1),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    // Order: docs, a.txt, b.txt, pack.zip.

    // Right-click an unselected archive: selects only it, and the menu offers extract.
    right_click(&view, cx, Some(3));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["pack.zip"]);
    let labels = menu_labels(&view, cx).expect("menu should be open");
    assert!(
        labels.contains(&t!("menu.extract_to", name = "pack").into_owned()),
        "{labels:?}"
    );
    assert!(labels.contains(&t!("menu.extract_here").into_owned()));
    // The bottom is a row of icon buttons (like the Windows 11 menu), with "Show more options"
    // above it.
    let icon_row = format!(
        "[{} {} {} {}]",
        t!("menu.cut"),
        t!("menu.copy"),
        t!("menu.rename"),
        t!("menu.delete")
    );
    assert_eq!(labels.last(), Some(&icon_row));
    assert!(
        labels.contains(&format!("{} ›", t!("menu.more_options"))),
        "{labels:?}"
    );
    assert!(
        labels.contains(&t!("menu.properties").into_owned()),
        "{labels:?}"
    );
    assert!(
        !labels.contains(&t!("menu.open_new_window").into_owned()),
        "files should not offer \"Open in new window\""
    );
    // The menu has focus: Esc closes it.
    cx.simulate_keystrokes("escape");
    assert!(menu_labels(&view, cx).is_none());

    // Right-click inside a multi-selection keeps it.
    cx.simulate_keystrokes("home down shift-down");
    right_click(&view, cx, Some(2));
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );
    let rename = t!("menu.rename").into_owned();
    let rename_enabled = view.update(cx, |v, _| {
        v.context_menu.open.as_ref().and_then(|m| {
            m.entries.iter().find_map(|e| match e {
                crate::explorer::MenuEntryForTest::Actions(items) => items
                    .iter()
                    .find(|i| i.label == rename.as_str())
                    .map(|i| i.enabled),
                _ => None,
            })
        })
    });
    // Multi-item rename is allowed ("name (1)", "name (2)", ...).
    assert_eq!(rename_enabled, Some(true));

    // Copy as path (quoted, one per line) and "Show more options" (background thread).
    run_command(&view, cx, MenuCommand::CopyPath);
    wait_shell("copy path", || shell.clipboard_text.lock().is_some());
    assert_eq!(
        shell.clipboard_text.lock().as_deref(),
        Some("\"C:\\c\\a.txt\"\r\n\"C:\\c\\b.txt\"")
    );
    // "Show more options": the Windows menu is read in the background on open and placed in the
    // submenu (earlier menus were each read once too).
    right_click(&view, cx, Some(2));
    let shell_state = |v: &Explorer| v.context_menu.open.as_ref().map(|m| m.shell_state());
    wait_until(cx, &view, "more options loaded", |v| {
        shell_state(v).is_some_and(|(loaded, _)| loaded)
    });
    // Reads from earlier right-clicks run in the background and may be recorded after this one, so
    // don't check only the last entry.
    let wanted = vec![PathBuf::from(r"C:\c\a.txt"), PathBuf::from(r"C:\c\b.txt")];
    assert!(shell.system_menus.lock().contains(&wanted));
    let session = view.update(cx, |v, _| shell_state(v)).unwrap().1.unwrap();
    // The Windows menu is drawn as an Arke menu: arrow keys enter and leave submenus, and the
    // choice
    // is sent back to the background.
    let at = |v: &Explorer, level| {
        v.context_menu
            .open
            .as_ref()
            .map(|m| (m.depth(), m.labels_at(level)))
    };
    cx.simulate_keystrokes("up right");
    assert_eq!(
        view.update(cx, |v, _| at(v, 1)),
        Some((
            1,
            vec![
                "Compress with 7-Zip".to_owned(),
                "—".to_owned(),
                "Send to ›".to_owned()
            ]
        ))
    );
    cx.simulate_keystrokes("down right");
    assert_eq!(
        view.update(cx, |v, _| at(v, 2)),
        Some((2, vec!["Desktop".to_owned(), "Mail recipient".to_owned()]))
    );
    cx.simulate_keystrokes("left");
    assert_eq!(view.update(cx, |v, _| at(v, 1)).map(|(d, _)| d), Some(1));
    cx.simulate_keystrokes("right down enter");
    wait_shell("run Windows menu item", || {
        !shell.shell_invoked.lock().is_empty()
    });
    assert_eq!(*shell.shell_invoked.lock(), [(session, 3)]);
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert!(
        !shell.shell_released.lock().contains(&session),
        "the invoked menu is released by the background thread"
    );
    // Closed without a choice: the background menu is released.
    right_click(&view, cx, Some(2));
    wait_until(cx, &view, "more options loaded", |v| {
        shell_state(v).is_some_and(|(loaded, _)| loaded)
    });
    let session = view.update(cx, |v, _| shell_state(v)).unwrap().1.unwrap();
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
    assert!(shell.shell_released.lock().contains(&session));

    // Empty space: selection cleared, folder menu.
    right_click(&view, cx, None);
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
    let labels = menu_labels(&view, cx).unwrap();
    assert_eq!(labels.first(), Some(&format!("{} ›", t!("menu.new"))));
    cx.simulate_keystrokes("escape");

    // Keyboard: Shift+F10 opens the menu; Down x8 then Enter runs the eighth enabled item (after
    // "Tags", "Add to favorites" and "Add to shelf"). Cut, copy, rename and delete are in the icon
    // row, and the keyboard uses their shortcuts.
    *shell.clipboard_text.lock() = None;
    cx.simulate_keystrokes("home down shift-f10");
    assert!(menu_labels(&view, cx).is_some());
    cx.simulate_keystrokes("down down down down down down down down enter");
    wait_shell("copy path", || shell.clipboard_text.lock().is_some());
    assert_eq!(
        shell.clipboard_text.lock().as_deref(),
        Some("\"C:\\c\\a.txt\"")
    );
    assert!(menu_labels(&view, cx).is_none());
}

/// Items disabled under "Context menu" settings are hidden along with adjacent separators; basic
/// items stay.
#[gpui::test]
fn hidden_menu_items_leave_the_context_menu(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("docs"), file("pack.zip", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    let new_tab = t!("menu.open_in_new_tab").into_owned();
    let compress = before_mark(&t!("menu.compress", name = MARK));
    let more_options = t!("menu.more_options").into_owned();
    right_click(&view, cx, Some(0));
    let before = menu_labels(&view, cx).unwrap();
    assert!(before.contains(&new_tab), "{before:?}");
    assert!(
        before.iter().any(|l| l.starts_with(compress.as_str())),
        "{before:?}"
    );
    assert!(
        before.iter().any(|l| l.starts_with(more_options.as_str())),
        "{before:?}"
    );
    cx.simulate_keystrokes("escape");

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.menu_hidden = ["new_tab", "extract", "archive", "more_options"]
                        .map(str::to_owned)
                        .to_vec();
                },
                cx,
            );
        });
    });
    right_click(&view, cx, Some(0));
    let after = menu_labels(&view, cx).unwrap();
    assert!(!after.contains(&new_tab), "{after:?}");
    assert!(
        !after.iter().any(|l| l.starts_with(compress.as_str())),
        "{after:?}"
    );
    assert!(
        !after.iter().any(|l| l.starts_with(more_options.as_str())),
        "{after:?}"
    );
    assert!(after.iter().any(|l| *l == t!("menu.open")), "{after:?}");
    // An archive's "Extract to" and "Extract here", one entry.
    cx.simulate_keystrokes("escape");
    right_click(&view, cx, Some(1));
    let zip = menu_labels(&view, cx).unwrap();
    let extract = [
        t!("menu.extract_here").into_owned(),
        t!("menu.extract_to", name = "pack").into_owned(),
    ];
    assert!(!zip.iter().any(|l| extract.contains(l)), "{zip:?}");
}

/// User-added apps appear in a file's "Open with" submenu, by name (#821), and in a folder's menu
/// as "Open with <app>" rows; they disappear once removed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn custom_open_with_programs_show_in_the_menu(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\ow", vec![dir("d"), file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\ow");
    wait_until(cx, &view, "load", loaded(r"C:\ow"));
    let set = |cx: &mut VisualTestContext, extra: Vec<PathBuf>| {
        cx.update(|_, cx| {
            SettingsStore::global(cx)
                .update(cx, |s, cx| s.update(|st| st.open_with_extra = extra, cx));
        });
    };
    let submenu = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        super::popup_menus::highlight_row(cx, &t!("menu.open_with_menu"));
        cx.simulate_keystrokes("right");
        view.update(cx, |v, _| {
            v.context_menu
                .open
                .as_ref()
                .map_or_else(Vec::new, |m| m.labels_at(1))
        })
    };
    set(cx, vec![PathBuf::from(r"C:\Tools\Notepad++\notepad++.exe")]);
    // Order: d, a.txt.
    right_click(&view, cx, Some(1));
    let labels = submenu(&view, cx);
    assert!(labels.iter().any(|l| l == "notepad++"), "{labels:?}");
    cx.simulate_keystrokes("escape escape");
    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels
            .iter()
            .any(|l| *l == t!("menu.open_with", name = "notepad++")),
        "a folder's: {labels:?}"
    );
    cx.simulate_keystrokes("escape");
    set(cx, Vec::new());
    right_click(&view, cx, Some(1));
    let labels = submenu(&view, cx);
    assert!(
        !labels.iter().any(|l| l.contains("notepad++")),
        "{labels:?}"
    );
}

/// #821: a file's "Open with" is a submenu, as in File Explorer, opened with its access key: the
/// apps Windows offers for the type, read only once it opens (never for a menu that doesn't open
/// it), then "Choose another app". The keyboard lands on the first app, and Enter opens the
/// file with it, off the UI thread.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn open_with_lists_the_types_apps_when_it_opens(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\ow", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.type_apps.lock().extend([
        (r"C:\Windows\notepad.exe".to_owned(), "Notepad".to_owned()),
        (
            "AppX43hnxtbyyps62jhe9sqpdzxn1790zetc".to_owned(),
            "Photos".to_owned(),
        ),
    ]);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\ow");
    wait_until(cx, &view, "load", loaded(r"C:\ow"));
    let reads = || {
        shell
            .type_apps_read
            .load(std::sync::atomic::Ordering::Relaxed)
    };

    right_click(&view, cx, Some(0));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&format!("{} ›", t!("menu.open_with_menu"))),
        "{labels:?}"
    );
    cx.run_until_parked();
    assert_eq!(
        reads(),
        0,
        "the menu doesn't wait for the apps, nor read them"
    );

    // Its access key, as "Open with…" had (H, as in File Explorer), opens it.
    cx.simulate_keystrokes(&t!("access.choose_app").to_lowercase());
    let want = [
        "Notepad".to_owned(),
        "Photos".to_owned(),
        "—".to_owned(),
        t!("menu.choose_another_app").into_owned(),
    ];
    wait_until(cx, &view, "the type's apps", |v| {
        v.context_menu
            .open
            .as_ref()
            .is_some_and(|m| m.depth() == 1 && m.labels_at(1) == want)
    });
    assert_eq!(reads(), 1);
    cx.simulate_keystrokes("enter");
    wait_shell("opened with Notepad", || {
        !shell.opened_with.lock().is_empty()
    });
    assert_eq!(
        *shell.opened_with.lock(),
        [(
            PathBuf::from(r"C:\ow\a.txt"),
            r"C:\Windows\notepad.exe".to_owned()
        )]
    );
    // From the view, in its order, as a double-click opens it: Photos opened this way steps
    // through the folder as the list shows it (#2172).
    let sort = view.update(cx, |v, _| v.sort);
    assert_eq!(*shell.opened_with_sorts.lock(), [Some(sort)]);
    assert!(shell.chose_app.lock().is_empty());
    assert!(view.update(cx, |v, _| v.context_menu.open.is_none()));
}

/// #114: a menu taller than the screen stays inside its work area and scrolls; the keyboard brings
/// the highlighted row into view.
#[gpui::test]
fn a_menu_taller_than_the_screen_scrolls(cx: &mut TestAppContext) {
    use crate::popup::{Monitor, ScreenRect};
    use gpui::{px, size};
    let work = ScreenRect::new(0, 0, 1920, 260);
    crate::popup::set_test_monitors(vec![Monitor {
        bounds: work,
        work,
        scale: 1.,
    }]);
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(size(px(900.), px(600.)));
    cx.run_until_parked();
    right_click(&view, cx, Some(0));
    cx.run_until_parked();
    let panel = |cx: &mut VisualTestContext| {
        view.update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().panel_for_test(0)
        })
    };
    let (bounds, offset) = panel(cx);
    let bounds = bounds.expect("menu drawn");
    assert!(bounds.size.height <= px(260.), "{bounds:?}");
    let placed = view
        .update(cx, |v, _| {
            v.context_menu.open.as_ref().unwrap().popup_for_test(0)
        })
        .and_then(|(_, placed)| placed)
        .expect("placed");
    assert!(
        placed.top >= work.top && placed.bottom <= work.bottom,
        "{placed:?}"
    );
    assert_eq!(offset, px(0.));
    // Up from nothing highlights the last row, at the bottom: the menu scrolls to it.
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    let (_, offset) = panel(cx);
    assert!(offset < px(0.), "scrolled down to the last row: {offset:?}");
}

/// A row of the list's menus shows its command's key on the right if and only if it has always
/// had one: Paste into a folder and Copy path have none (Ctrl+V and Ctrl+Shift+C are not about
/// that row), Open in new tab, Add to shelf, and on the blank space Paste, Undo and Refresh do.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_lists_menus_show_a_key_only_on_the_rows_that_always_had_one(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\k",
        vec![dir("sub"), file("a.txt", 1), file("b.txt", 1)],
    );
    fs.insert_dir(r"C:\k\sub", vec![file("in.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\other\x.txt")],
            cut: false,
        },
        1,
    ));
    let (view, cx) = setup(cx, fs, shell, r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    let paste = t!("menu.paste").into_owned();
    let copy_path = t!("menu.copy_path").into_owned();
    let new_tab = t!("menu.open_in_new_tab").into_owned();
    let to_shelf = t!("menu.add_to_shelf").into_owned();
    let refresh = t!("menu.refresh").into_owned();
    // Each menu: the rows it has among these, with the key they show (`None`: a row with none).
    let probes = [&paste, &copy_path, &new_tab, &to_shelf, &refresh];
    let keys = |cx: &mut VisualTestContext| -> Vec<(String, Option<&'static str>)> {
        view.update(cx, |v, _| {
            let menu = v.context_menu.open.as_ref().expect("a menu opens");
            let shown = menu.labels();
            probes
                .iter()
                .filter(|label| shown.contains(label))
                .map(|label| ((*label).clone(), menu.shortcut_of(label)))
                .collect()
        })
    };
    let row = |label: &String, key| (label.clone(), key);

    // A folder, with something to paste: into it, with no key.
    right_click(&view, cx, Some(0));
    assert_eq!(
        keys(cx),
        [
            row(&paste, None),
            row(&copy_path, None),
            row(&new_tab, Some("Ctrl+Enter")),
            row(&to_shelf, Some("Ctrl+Shift+A")),
        ]
    );
    // A file.
    right_click(&view, cx, Some(1));
    assert_eq!(
        keys(cx),
        [row(&copy_path, None), row(&to_shelf, Some("Ctrl+Shift+A"))]
    );
    // Several items.
    cx.simulate_keystrokes("ctrl-a");
    right_click(&view, cx, Some(1));
    let several = keys(cx);
    assert!(
        several.contains(&row(&to_shelf, Some("Ctrl+Shift+A"))),
        "{several:?}"
    );
    assert!(several.contains(&row(&copy_path, None)), "{several:?}");
    // The blank space.
    cx.simulate_keystrokes("escape");
    right_click(&view, cx, None);
    assert_eq!(
        keys(cx),
        [
            row(&paste, Some("Ctrl+V")),
            row(&copy_path, None),
            row(&refresh, Some("F5")),
        ]
    );
}
