// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: network drives, servers and remote locations.

use super::screen::{Node, Screen};
use super::*;

/// The control labelled `name` in the open dialog.
fn in_dialog<'a>(screen: &'a Screen, name: &str) -> Option<Node<'a>> {
    screen
        .with_role("Dialog")
        .flat_map(|dialog| dialog.descendants())
        .find(|n| n.label() == name)
}

/// Puts the keyboard in the dialog's field labelled `name` and types `text` over what it holds,
/// as the user does.
pub(super) fn type_in(cx: &mut VisualTestContext, name: &str, text: &str) {
    let id = in_dialog(&Screen::read(cx), name)
        .unwrap_or_else(|| panic!("no field {name:?} in the dialog"))
        .id();
    cx.simulate_a11y_action(id, gpui::AccessibleAction::Focus);
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a backspace");
    if !text.is_empty() {
        cx.simulate_input(text);
    }
}

/// Presses the dialog's control labelled `name`, as a screen reader's "click" does.
pub(super) fn press(cx: &mut VisualTestContext, name: &str) {
    let id = in_dialog(&Screen::read(cx), name)
        .unwrap_or_else(|| panic!("no control {name:?} in the dialog"))
        .id();
    cx.simulate_a11y_action(id, gpui::AccessibleAction::Click);
    cx.run_until_parked();
}

/// What the dialog's field labelled `name` holds, as a screen reader reads it; `None` when no
/// such field can be typed in.
pub(super) fn field_text(cx: &mut VisualTestContext, name: &str) -> Option<String> {
    let screen = Screen::read(cx);
    let field = in_dialog(&screen, name).filter(|n| n.role() == "TextInput")?;
    Some(
        field
            .children()
            .first()
            .map_or_default(|run| run.value().to_owned()),
    )
}

/// What the open dialog reads out as alerts: its warning and its error.
pub(super) fn alerts(cx: &mut VisualTestContext) -> Vec<String> {
    let screen = Screen::read(cx);
    screen
        .with_role("Dialog")
        .flat_map(|dialog| dialog.descendants())
        .filter(|n| n.role() == "Alert")
        .map(|n| n.label().to_owned())
        .collect()
}

/// #1007: a share whose root holds a folder shortcut's two files, pointing back at the share, was
/// opened over and over. It is listed as it is, and F5 keeps it on screen.
#[gpui::test]
fn a_folder_shortcut_to_itself_is_listed(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let share = r"\\nas\Common Folders";
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    fs.insert_dir(
        share,
        vec![
            file("desktop.ini", 64),
            file("plan.txt", 1),
            file("target.lnk", 128),
        ],
    );
    fs.set_content(
        format!(r"{share}\desktop.ini"),
        b"[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n"
            .to_vec(),
    );
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().push((
        PathBuf::from(format!(r"{share}\target.lnk")),
        PathBuf::from(share),
        true,
    ));
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), shell, r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    view.update(cx, |v, cx| v.navigate(share.into(), NavKind::New, cx));
    wait_until(cx, &view, "the share is listed", loaded(share));
    fs.insert_dir(
        share,
        vec![
            file("desktop.ini", 64),
            file("new.txt", 1),
            file("target.lnk", 128),
        ],
    );
    view.update(cx, |v, cx| v.navigate(share.into(), NavKind::Refresh, cx));
    wait_until(cx, &view, "refreshed", |v| {
        names(v).iter().any(|name| name == "new.txt")
    });
    view.read_with(cx, |v, _| {
        assert!(v.history.can_go_back());
        assert_eq!(
            v.history.back_target(),
            Some(&arke_core::Location::Folder(r"C:\o".into())),
            "one step in the history"
        );
    });
}

/// Map network drive: Arke's dialog collects folder, letter and credentials and connects in the
/// background. Failures show in the dialog for editing; it closes only on success. The password
/// never appears in debug output.
#[gpui::test]
fn network_drive_dialog_connects_in_the_background(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(
                NetDialogKind::Map {
                    letters: vec!['Y', 'Z'],
                },
                None,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some(),
        "dialog should be open"
    );
    let fill = |cx: &mut VisualTestContext, folder: &str, user: &str, password: &str| {
        type_in(cx, &t!("net.folder"), folder);
        type_in(cx, &t!("net.user_optional"), user);
        type_in(cx, &t!("net.password"), password);
        cx.simulate_keystrokes("enter");
    };
    let wait_for =
        |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{what}: error {:?}, requests {:?}",
                    alerts(cx),
                    shell.net_connects.lock()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };

    // Invalid folder: not submitted, error shown directly.
    fill(cx, "nas", "bob", "secret");
    assert_eq!(alerts(cx), [t!("net.need_folder")]);
    assert!(shell.net_connects.lock().is_empty());

    // Wrong password: reason shown in the dialog, which stays open.
    fill(cx, r"\\nas\media", "bob", "wrong");
    wait_for(cx, "failure not reported", &|cx| {
        alerts(cx) == [t!("net.bad_login")]
    });
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some());

    // Correct: connects and the dialog closes.
    fill(cx, r"\\nas\media", "bob", "secret");
    wait_for(cx, "dialog did not close", &|cx| {
        ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_none()
    });
    let requests = shell.net_connects.lock().clone();
    let last = requests.last().unwrap();
    assert_eq!(last.share, PathBuf::from(r"\\nas\media"));
    assert_eq!(
        last.drive,
        Some('Z'),
        "should default to the last drive letter"
    );
    assert_eq!(
        last.credentials,
        Some(("bob".to_owned(), "secret".to_owned()))
    );
    assert!(!last.remember);
    assert!(
        shell.network_locations.lock().is_empty(),
        "a letter is no location"
    );
    let shown = format!("{last:?}");
    assert!(
        shown.contains("bob") && !shown.contains("secret"),
        "{shown}"
    );
}

/// The drive letter is chosen in a dropdown: the last free letter first, none at the top of its
/// list, by the arrow keys, a typed letter or a click. The list is in a window of its own that a
/// small main window doesn't cut off, and Esc or a press beside it closes it alone.
#[gpui::test]
fn the_drive_letter_is_chosen_in_a_dropdown(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(640.), gpui::px(480.)));
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let letters = ('D'..='Z').collect();
            ws.open_net_dialog(NetDialogKind::Map { letters }, None, window, cx);
        });
    });
    cx.run_until_parked();
    // What is read of the dropdown: its value and whether its list is open.
    let shown = |cx: &mut VisualTestContext| {
        let screen = Screen::read(cx);
        let combo = in_dialog(&screen, &t!("net.letter")).expect("the dropdown is in the dialog");
        assert_eq!(combo.role(), "ComboBox");
        (combo.value().to_owned(), combo.expanded() == Some(true))
    };
    // The windows of open lists. One that closed takes its window with it once that draws again.
    let lists = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            for popup in crate::popup::open_popups(cx) {
                let _ = popup.update(cx, |_, window, _| window.refresh());
            }
        });
        cx.run_until_parked();
        cx.update(|_, cx| crate::popup::open_popups(cx))
    };
    let none = t!("net.no_letter").into_owned();
    assert_eq!(shown(cx), ("Z:".to_owned(), false));

    super::screen::expand(cx, &t!("net.letter"));
    assert_eq!(shown(cx), ("Z:".to_owned(), true));
    let open = lists(cx);
    assert_eq!(open.len(), 1, "the list is a window of its own");
    let mut list = VisualTestContext::from_window(open[0].into(), &cx.cx);
    let panel = list
        .debug_bounds("net-letter-list")
        .expect("the list is drawn");
    assert!(
        panel.size.height <= crate::components::dropdown::max_h(),
        "24 rows scroll: {panel:?}"
    );
    let row = list
        .debug_bounds("net-letter-option-23")
        .expect("it opens at the chosen letter");
    assert!(
        row.size.width >= panel.size.width - crate::theme::menu_inset() * 4.,
        "a row fills the list: {row:?} in {panel:?}"
    );

    // The keys move in the open list, and what they are on is read; Enter chooses it.
    cx.simulate_keystrokes("up");
    assert_eq!(shown(cx), ("Y:".to_owned(), true));
    cx.simulate_keystrokes("m");
    assert_eq!(shown(cx), ("M:".to_owned(), true));
    cx.simulate_keystrokes("enter");
    super::dialog_keys::release(cx, "enter");
    assert_eq!(shown(cx), ("M:".to_owned(), false));
    assert!(lists(cx).is_empty(), "the list is gone");

    // Closed, the keys choose at once.
    cx.simulate_keystrokes("home");
    assert_eq!(shown(cx), (none, false));
    cx.simulate_keystrokes("x");
    assert_eq!(shown(cx), ("X:".to_owned(), false));

    // Esc, then a press beside it, close the list and leave the dialog and the letter.
    cx.simulate_keystrokes("alt-down up escape");
    assert_eq!(shown(cx), ("X:".to_owned(), false));
    cx.simulate_keystrokes("f4");
    assert!(shown(cx).1);
    cx.simulate_click(
        gpui::point(gpui::px(4.), gpui::px(470.)),
        gpui::Modifiers::none(),
    );
    assert_eq!(shown(cx), ("X:".to_owned(), false));

    // A click on an option chooses it.
    cx.simulate_keystrokes("f4");
    cx.run_until_parked();
    let mut list = VisualTestContext::from_window(lists(cx)[0].into(), &cx.cx);
    let row = list
        .debug_bounds("net-letter-option-20")
        .expect("W: is in view")
        .center();
    list.simulate_click(row, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(shown(cx), ("W:".to_owned(), false));

    // It is the letter asked for.
    type_in(cx, &t!("net.folder"), r"\\nas\media");
    cx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(20);
    while ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "dialog did not close");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(shell.net_connects.lock().last().unwrap().drive, Some('W'));
}

/// #1291: a share added without a drive letter is kept as a network location, which the sidebar
/// lists under Network under its own name; a mapped letter makes none.
#[gpui::test]
fn a_share_without_a_letter_becomes_a_network_location(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            // Every letter is taken: there is none to map.
            ws.open_net_dialog(
                NetDialogKind::Map {
                    letters: Vec::new(),
                },
                None,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    type_in(cx, &t!("net.folder"), r"\\nas\media");
    cx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(20);
    while ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some() {
        cx.run_until_parked();
        assert!(
            Instant::now() < deadline,
            "dialog did not close: {:?}",
            alerts(cx)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(shell.net_connects.lock().last().unwrap().drive, None);
    assert_eq!(
        *shell.network_locations.lock(),
        [PathBuf::from(r"\\nas\media")]
    );
}

/// #1650: when Windows won't keep the remembered credentials the connection is still made: the
/// dialog closes as on any success, and the error line of the folder says what failed.
#[gpui::test]
fn a_login_windows_would_not_remember_still_connects(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let kind = NetDialogKind::Map { letters: vec!['Z'] };
            ws.open_net_dialog(kind, None, window, cx);
        });
    });
    cx.run_until_parked();
    type_in(cx, &t!("net.folder"), r"\\nas\media");
    type_in(cx, &t!("net.user_optional"), "bob");
    type_in(cx, &t!("net.password"), "unsaved");
    press(cx, &t!("net.remember"));
    cx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(20);
    while ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some() {
        cx.run_until_parked();
        assert!(
            Instant::now() < deadline,
            "dialog did not close: {:?}",
            alerts(cx)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(shell.net_connects.lock().last().is_some_and(|r| r.remember));
    assert_eq!(
        view.read_with(cx, |v, _| v.error.clone()),
        Some(t!("net.not_remembered", code = 5).into_owned())
    );
}

/// #2214: where shares are folders the system mounts (Linux, through gvfs), an address typed in
/// the path bar opens in its share's folder once mounted; before, it asks to sign in, mounts the
/// share and then opens the folder asked for in it.
#[gpui::test]
fn a_typed_share_is_mounted_and_opened_in_its_folder(cx: &mut TestAppContext) {
    // Linux is where it is for: with the paths of the system the test runs on.
    let [start, mounts, films] = if cfg!(windows) {
        [r"C:\o", r"C:\mnt", r"C:\mnt\nas\media\films"]
    } else {
        ["/o", "/mnt", "/mnt/nas/media/films"]
    };
    let fs = FakeFs::new();
    fs.insert_dir(start, vec![file("a.txt", 1)]);
    fs.insert_dir(films, vec![file("clip.mp4", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.smb_mounts.lock() = Some((PathBuf::from(mounts), Vec::new()));
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), start);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(start));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);

    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("smb://nas/media/films");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_some());
    type_in(cx, &t!("net.user"), "bob");
    type_in(cx, &t!("net.password"), "pw");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the share's folder", loaded(films));
    let asked = shell.net_connects.lock().clone();
    assert_eq!(asked.len(), 1);
    let parts = asked[0].share.to_str().and_then(arke_core::net::smb_parts);
    assert_eq!(
        parts.map(|(server, share, _)| (server, share)),
        Some(("nas".into(), "media".into()))
    );

    // Mounted now: opened at once, in any case, without asking again.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(start), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "back", loaded(start));
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(r"\\NAS\Media\films");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "again", loaded(films));
    assert_eq!(shell.net_connects.lock().len(), 1);
    assert!(ws.update(cx, |ws, _| ws.net_dialog_for_test()).is_none());
}

/// Remote folders compare exactly (a server may tell `Docs` from `docs`), local ones ignoring
/// case and a trailing separator, and a local path is never the same as a remote one.
#[test]
fn same_folder_tells_remote_and_local_paths_apart() {
    use crate::explorer::same_folder;
    let same = |a: &str, b: &str| same_folder(Path::new(a), Path::new(b));
    if cfg!(windows) {
        assert!(same(r"C:\Docs", r"c:\docs\"));
    } else {
        // Elsewhere local names keep their case.
        assert!(same("/home/Docs", "/home/Docs/"));
        assert!(!same("/home/Docs", "/home/docs"));
    }
    assert!(same("sftp://u@nas/docs", "sftp://u@nas/docs/"));
    assert!(!same("sftp://u@nas/Docs", "sftp://u@nas/docs"));
    assert!(!same(r"C:\docs", "sftp://u@nas/docs"));
    assert!(!same("sftp://u@nas/docs", r"\\nas\docs"));
}

/// The remote wrapper must pass every local call through to the Windows shell: trait methods with
/// a default (PDF pages, cloud states, drive keys) are easy to miss there and would quietly turn
/// the feature off.
#[test]
fn remote_shell_passes_local_calls_through_and_keeps_servers_out() {
    let inner = Arc::new(FakeShell::default());
    let shell = crate::remote_shell::RemoteShell::new(
        Arc::clone(&inner) as Arc<dyn crate::shell::Shell>,
        crate::remote_shell::test_remotes(),
    );
    let local = Path::new(r"C:\docs\a.pdf");
    let server = Path::new("sftp://u@h/docs/a.pdf");
    assert!(shell.render_pdf(local, 0, (10, 10)).is_ok());
    assert!(matches!(
        shell.render_pdf(server, 0, (10, 10)),
        Err(ShellError::NotOnRemote)
    ));
    assert_eq!(inner.pdf_renders.lock().len(), 1);
    let _ = shell.cloud_scan(Path::new(r"C:\docs"), &[]);
    let _ = shell.cloud_scan(Path::new("sftp://u@h/docs"), &[]);
    assert_eq!(inner.cloud_scans.lock().len(), 1);
    assert_eq!(shell.drive_key(local), inner.drive_key(local));
    if cfg!(windows) {
        assert_eq!(shell.drive_key(local), "C:");
    }
    assert_eq!(shell.drive_key(server), "sftp://u@h");
}

/// `\\server` lists its disk shares (no `$` shares while hidden items are off); Up from a share
/// goes back to the server with the share selected.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn server_lists_its_shares_and_up_returns_to_it(cx: &mut TestAppContext) {
    use arke_core::net::{STYPE_DISKTREE, Share};
    let fs = FakeFs::new();
    fs.insert_many(r"\\nas\team", 2);
    let shell = Arc::new(FakeShell::default());
    *shell.net_probe.lock() = Some(Arc::new(SharesProbe(vec![
        Share {
            name: "public".into(),
            kind: STYPE_DISKTREE,
        },
        Share {
            name: "team".into(),
            kind: STYPE_DISKTREE,
        },
        Share {
            name: "C$".into(),
            kind: STYPE_DISKTREE | 0x8000_0000,
        },
        Share {
            name: "IPC$".into(),
            kind: 3 | 0x8000_0000,
        },
    ])));
    let (view, cx) = setup(cx, fs, shell, r"\\nas");
    wait_until(cx, &view, "the server's shares", loaded(r"\\nas"));
    view.update(cx, |v, _| {
        let mut shown = names(v);
        shown.sort();
        assert_eq!(shown, ["public", "team"]);
        assert_eq!(v.tab_title().as_ref(), "nas");
    });
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\nas\team"), NavKind::New, cx);
    });
    wait_until(cx, &view, "into a share", loaded(r"\\nas\team"));
    assert_eq!(view.update(cx, |v, _| names(v).len()), 2);
    cx.dispatch_action(crate::explorer::GoUp);
    wait_until(cx, &view, "up to the server", loaded(r"\\nas"));
    wait_until(cx, &view, "the share selected", |v| {
        selected_name(v).as_deref() == Some("team")
    });
}

/// #676: a bare server typed in the address bar, a name or an IP address with no share, lists its
/// shares here; File Explorer is not asked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_server_typed_in_the_address_bar_lists_its_shares(cx: &mut TestAppContext) {
    use arke_core::net::{STYPE_DISKTREE, Share};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let shell = Arc::new(FakeShell::default());
    *shell.net_probe.lock() = Some(Arc::new(SharesProbe(vec![Share {
        name: "docs".into(),
        kind: STYPE_DISKTREE,
    }])));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\t");
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    for server in [r"\\192.168.1.5", r"\\192.168.1.5\", r"\\nas"] {
        cx.dispatch_action(FocusPathBar);
        cx.simulate_input(server);
        cx.simulate_keystrokes("enter");
        let shown = server.trim_end_matches('\\');
        wait_until(cx, &view, "the server's shares", loaded(shown));
        view.update(cx, |v, _| assert_eq!(names(v), ["docs"], "{server}"));
    }
    assert!(shell.namespace_opened.lock().is_empty());
    assert!(shell.revealed.lock().is_empty());
}

/// The shares of a server with a printer and the drivers for it, no folder.
fn print_server() -> Arc<SharesProbe> {
    let share = |name: &str, kind| arke_core::net::Share {
        name: name.into(),
        kind,
    };
    Arc::new(SharesProbe(vec![
        share("Laser", 1),
        share("print$", arke_core::net::STYPE_DISKTREE),
        share("IPC$", 3 | 0x8000_0000),
    ]))
}

/// #2758: a server that shares only printers, typed in the address bar, opens in File Explorer,
/// which lists them. Not one a restored tab comes back on, nor on the way back to it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_print_server_typed_in_the_address_bar_opens_in_file_explorer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let shell = Arc::new(FakeShell::default());
    *shell.net_probe.lock() = Some(print_server());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"\\print");
    wait_until(cx, &view, "the pane's first folder", loaded(r"\\print"));
    let go = |cx: &mut VisualTestContext, path: &str| {
        cx.dispatch_action(FocusPathBar);
        cx.simulate_input(path);
        cx.simulate_keystrokes("enter");
        wait_until(cx, &view, path, loaded(path));
    };
    go(cx, r"C:\t");
    cx.dispatch_action(crate::explorer::GoBack);
    wait_until(cx, &view, "back", loaded(r"\\print"));
    go(cx, r"C:\t");
    go(cx, r"\\print");
    wait_shell_in(cx, "File Explorer", || !shell.revealed.lock().is_empty());
    assert_eq!(
        *shell.revealed.lock(),
        [(PathBuf::from(r"\\print"), false)],
        "asked for once"
    );
}

/// #2758: the same for one opened in a tab of its own, while a request from another program is
/// handed over where it came in (#2142), not here as well.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_print_server_opened_in_a_new_tab_opens_in_file_explorer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let shell = Arc::new(FakeShell::default());
    *shell.net_probe.lock() = Some(print_server());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| {
        let target = arke_core::takeover::Target::Folder(PathBuf::from(r"\\asked"));
        ws.open_external(target, Vec::new(), window, cx);
    });
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "from another program", loaded(r"\\asked"));
    ws.update_in(cx, |ws, window, cx| {
        ws.open_folder_tab(PathBuf::from(r"\\print"), usize::MAX, true, window, cx);
    });
    wait_shell_in(cx, "File Explorer", || !shell.revealed.lock().is_empty());
    assert_eq!(*shell.revealed.lock(), [(PathBuf::from(r"\\print"), false)]);
}

/// A server's shares are only listed: nothing deletes, renames or moves a share root, or creates
/// items straight in a server. Copying a share elsewhere and working inside a share still run.
#[test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn share_roots_are_never_changed() {
    use crate::explorer::changes_share_list;
    let p = PathBuf::from;
    let share = PathBuf::from(r"\\nas").join("team");
    assert!(changes_share_list(&FileOp::Delete {
        paths: vec![share.clone()],
        recycle: true,
    }));
    assert!(changes_share_list(&FileOp::Rename {
        path: p(r"\\nas\team\"),
        new_name: "x".into(),
    }));
    assert!(changes_share_list(&FileOp::RenameMany {
        items: vec![(share.clone(), "x".into())],
    }));
    assert!(changes_share_list(&FileOp::Move {
        sources: vec![share.clone()],
        dest: p(r"C:\backup"),
    }));
    assert!(changes_share_list(&FileOp::Copy {
        sources: vec![p(r"C:\a.txt")],
        dest: p(r"\\nas"),
    }));
    assert!(changes_share_list(&FileOp::NewFolder {
        parent: p(r"\\nas"),
        name: "New folder".into(),
    }));
    assert!(!changes_share_list(&FileOp::Copy {
        sources: vec![share.clone()],
        dest: p(r"C:\backup"),
    }));
    assert!(!changes_share_list(&FileOp::Delete {
        paths: vec![share.join("old.txt")],
        recycle: true,
    }));
    assert!(!changes_share_list(&FileOp::NewFolder {
        parent: share,
        name: "New folder".into(),
    }));
}

/// #1791: where the shell can't connect to SMB shares (a fake without the capability, so this
/// holds on any system), the add dialog doesn't offer a shared folder and starts on the first kind
/// that works, and `smb://` or `\\server\share` in the path bar says so instead of failing.
#[gpui::test]
fn smb_is_not_offered_where_the_shell_cannot_connect_to_it(cx: &mut TestAppContext) {
    use crate::net_dialog::NetDialogKind;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell
        .no_smb
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_net_dialog(NetDialogKind::Map { letters: vec![] }, None, window, cx);
        });
    });
    cx.run_until_parked();
    let screen = Screen::read(cx);
    assert!(in_dialog(&screen, &t!("net.proto_smb")).is_none());
    assert!(in_dialog(&screen, &t!("net.proto_sftp")).is_some());
    // Started on the first one that works: its host field is there, not the share's.
    assert!(field_text(cx, &t!("net.host")).is_some());
    assert!(field_text(cx, &t!("net.folder")).is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let say = t!("net.smb_unsupported").into_owned();
    for typed in ["smb://nas/media", r"\\nas\media"] {
        cx.dispatch_action(FocusPathBar);
        cx.simulate_input(typed);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(view.update(cx, |v, _| v.error.clone()), Some(say.clone()));
        view.update(cx, |v, _| v.error = None);
    }
}
