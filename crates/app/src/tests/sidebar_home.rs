// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the sidebar and the Home page.

use super::*;

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn pin_folders_favorites_and_expand_the_tree(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("a"), dir("b"), file("f.txt", 1)]);
    fs.insert_dir(
        r"C:\p\b",
        vec![dir("y"), dir("x"), dir("Z"), file("g.txt", 1)],
    );
    fs.insert_dir(r"C:\p\b\x", vec![dir("deep")]);
    fs.insert_many(r"C:\p\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    wait_until(cx, &view, "sidebar", |v| !v.places.is_empty());
    let b = PathBuf::from(r"C:\p\b");

    // Folder context menu: add to the sidebar's favorites.
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).expect("menu should be open");
    assert!(
        labels.contains(&t!("sidebar.add_favorite").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::TogglePin);
    // One entry: goes to a free tile (one after the default Desktop), not the list.
    assert_eq!(
        labels
            .iter()
            .filter(|l| l.to_lowercase().contains("favorite"))
            .count(),
        1,
        "a single \"Add to favorites\" item: {labels:?}"
    );
    assert_eq!(
        settings(cx).favorites,
        Some(vec![PathBuf::from(r"C:\home\Desktop"), b.clone()])
    );
    assert!(settings(cx).pinned.is_empty());
    // Already a favorite: the menu shows "Remove from favorites", which takes it off the tiles.
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("sidebar.remove_favorite").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::TogglePin);
    assert_eq!(
        settings(cx).favorites,
        Some(vec![PathBuf::from(r"C:\home\Desktop")])
    );

    // Tree: expanding b lists subfolders (no files) in the background, in case-insensitive natural
    // order. Folders without subfolders are detected up front (no expand chevron).
    // Pinned to the list, b's row has a chevron to click.
    let pin = b.clone();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(move |st| st.pinned = vec![pin], cx));
    });
    let chevron: &'static str = format!("fchev-0-{}", b.display()).leak();
    let deadline = Instant::now() + Duration::from_secs(20);
    while cx.debug_bounds(chevron).is_none() {
        assert!(Instant::now() < deadline, "{chevron} never drawn");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    click_drawn(cx, chevron);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if let Some(children) = ws.update(cx, |ws, cx| {
            ws.sidebar().read(cx).tree().children(&b).cloned().flatten()
        }) {
            assert_eq!(*children, [b.join("x"), b.join("y"), b.join("Z")]);
            ws.update(cx, |ws, cx| {
                assert!(
                    !ws.sidebar().read(cx).tree().is_leaf(&b.join("x")),
                    "x has subfolders"
                );
                assert!(ws.sidebar().read(cx).tree().is_leaf(&b.join("y")));
                assert!(ws.sidebar().read(cx).tree().is_leaf(&b.join("Z")));
            });
            break;
        }
        assert!(Instant::now() < deadline, "subfolders not listed");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Entering a folder records it in Recent (for Ctrl+T).
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\p\a"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\p\a"));
    assert_eq!(
        session_state(cx).recent.first(),
        Some(&PathBuf::from(r"C:\p\a"))
    );
}

/// A share opened again moves to the front of Home's network cards (the one used last first),
/// and opening shares writes nothing: neither the settings file nor, until Arke is left, the
/// session's (0.14.2).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_share_opened_again_comes_first_on_home_without_a_write(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let session = crate::session_state::path_beside(&settings);
    let store =
        cx.update(|cx| crate::settings::SettingsStore::reading_slowly(settings.clone(), cx));
    store.update(cx, |s, cx| s.finish_reading(&settings, cx));
    let fs = FakeFs::new();
    for folder in [r"C:\t", r"\\nas\one", r"\\nas\two"] {
        fs.insert_many(folder, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "t", loaded(r"C:\t"));
    let shares = |cx: &mut VisualTestContext| session_state(cx).net_places;
    for share in [r"\\nas\one", r"\\nas\two"] {
        view.update(cx, |v, cx| {
            v.navigate(PathBuf::from(share), NavKind::New, cx);
        });
        wait_until(cx, &view, share, loaded(share));
    }
    assert_eq!(
        shares(cx),
        [PathBuf::from(r"\\nas\two"), PathBuf::from(r"\\nas\one")]
    );
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\nas\one"), NavKind::New, cx);
    });
    wait_until(cx, &view, "one again", loaded(r"\\nas\one"));
    assert_eq!(
        shares(cx),
        [PathBuf::from(r"\\nas\one"), PathBuf::from(r"\\nas\two")],
        "opened again: first"
    );

    // Home's cards follow the list.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    let cards: Vec<String> = screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| n.element().contains("\"home-net\""))
        .map(|n| n.label().to_owned())
        .collect();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(
        cards[0].contains("one") && cards[1].contains("two"),
        "{cards:?}"
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(!settings.exists(), "no setting changed");
    assert!(!session.exists(), "written when Arke is left, not before");
}

/// Home lists only the ten most recent files, newest first, even if the shell returns more.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_lists_the_ten_most_recent_files(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let now = SystemTime::now();
    *shell.recent.lock() = (0..15)
        .map(|i| crate::home::RecentFile {
            path: PathBuf::from(format!(r"C:\docs\file{i}.txt")),
            used: now - Duration::from_secs(60 * i),
        })
        .collect();
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    // Tall enough that every row is on the page.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    // The recent files as Home lists them, by name ("file0.txt, docs": name, folder).
    let rows = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::Screen::read(cx)
            .in_order()
            .into_iter()
            .filter(|n| n.role() == "Button" && n.element().contains("\"home-recent\""))
            .map(|n| n.label().split(", ").next().unwrap_or_default().to_owned())
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let listed = loop {
        let listed = rows(cx);
        if !listed.is_empty() {
            break listed;
        }
        assert!(Instant::now() < deadline, "recent files never loaded");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(*shell.recent_limit.lock(), Some(crate::home::RECENT_MAX));
    assert_eq!(listed.len(), 10, "{listed:?}");
    assert_eq!(listed[0], "file0.txt");
    assert_eq!(listed[9], "file9.txt");
}

/// Coming back to Arke reads Windows' recent files again only when they changed (the Recent
/// folder is watched), not at every activation; Quick Access's pins likewise (0.14.2).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn activation_reads_the_recent_items_only_when_they_changed(cx: &mut TestAppContext) {
    fn wait(cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    /// Another program in front, then Arke again; what that started on threads is done.
    fn come_back(cx: &mut VisualTestContext) {
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
    }
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    fs.insert_dir(r"C:\Recent", vec![dir("AutomaticDestinations")]);
    fs.insert_dir(r"C:\Recent\AutomaticDestinations", Vec::new());
    let recent = PathBuf::from(r"C:\Recent");
    let jump_lists = recent.join("AutomaticDestinations");
    let shell = Arc::new(FakeShell::default());
    *shell.recent_items.lock() = Some((
        recent.clone(),
        jump_lists.join("f01b4d95cf55d32a.automaticDestinations-ms"),
    ));
    let (_ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    open_home(cx, false);
    let reads = || shell.recent_reads.load(Ordering::Relaxed);
    let pins_unread =
        |cx: &mut VisualTestContext| cx.update(|_, cx| crate::recent_watch::pins_unread(cx));
    // The first activation starts the watch, and reads as before until it is up.
    come_back(cx);
    wait(cx, "watched", &|cx: &mut VisualTestContext| {
        cx.update(|_, cx| crate::recent_watch::files_seen(cx).is_some())
            && fs.watcher_count(&jump_lists) == 1
    });
    // The page read before the watch was up: once more.
    come_back(cx);
    let read = reads();

    // Nothing changed: coming back reads nothing.
    come_back(cx);
    come_back(cx);
    assert_eq!(reads(), read, "not read again");

    // Another program used a file: the recent files are read again at the next return.
    fs.emit_changed(&recent, &["report.docx.lnk"]);
    come_back(cx);
    wait(cx, "read again", &|_: &mut VisualTestContext| {
        reads() == read + 1
    });

    // Quick Access's pins: unread only once File Explorer's own jump list changed, not another
    // program's.
    cx.update(|_, cx| crate::recent_watch::pins_reading(cx));
    assert!(!pins_unread(cx));
    fs.emit_changed(&jump_lists, &["9b9cdc69c1c24e2b.automaticDestinations-ms"]);
    cx.run_until_parked();
    assert!(!pins_unread(cx), "another program's jump list");
    fs.emit_changed(&jump_lists, &["f01b4d95cf55d32a.automaticDestinations-ms"]);
    wait(cx, "pins changed", &|cx: &mut VisualTestContext| {
        cx.update(|_, cx| crate::recent_watch::pins_unread(cx))
    });
    assert_eq!(reads(), read + 1, "the recent files didn't change");
}

/// Home's recent files are named as the list names them: without their extension while extensions
/// are hidden, and a shortcut without its own always.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_names_recent_files_as_the_list_does(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let now = SystemTime::now();
    *shell.recent.lock() = ["report.final.txt", ".env", "site.url"]
        .map(|name| crate::home::RecentFile {
            path: Path::new(r"C:\docs").join(name),
            used: now,
        })
        .to_vec();
    let (_ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\t");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    let rows = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::Screen::read(cx)
            .in_order()
            .into_iter()
            .filter(|n| n.role() == "Button" && n.element().contains("\"home-recent\""))
            .map(|n| n.label().split(", ").next().unwrap_or_default().to_owned())
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while rows(cx).is_empty() {
        assert!(Instant::now() < deadline, "recent files never loaded");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(rows(cx), ["report.final.txt", ".env", "site"]);
    change_settings(cx, |st| st.show_extensions = false);
    assert_eq!(rows(cx), ["report.final", ".env", "site"]);
}

/// #330: a drive plugged in while Arke runs shows in the sidebar of every window right away,
/// not only after a restart, and goes away when pulled out.
#[gpui::test]
fn a_drive_plugged_in_shows_in_the_sidebar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\d");
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let has_usb = |v: &Explorer| v.places.iter().any(|p| p.path == Path::new(r"E:\"));
    assert!(!view.update(cx, |v, _| has_usb(v)));

    shell.extra_places.lock().push(Place {
        label: "USB Drive (E:)".into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait_until(cx, &view, "the new drive", has_usb);

    shell.extra_places.lock().clear();
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait_until(cx, &view, "the drive gone", |v| !has_usb(v));
}

/// Places are named as they are read, so another language reads them again.
#[gpui::test]
fn places_are_named_in_the_new_language(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\d");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let store = cx.cx.update(crate::settings::SettingsStore::global);
    cx.cx
        .update(|cx| crate::follow_settings::follow_language_setting(&store, cx));
    cx.run_until_parked();

    // What the system calls it now.
    shell.extra_places.lock().push(Place {
        label: "Bureau".into(),
        path: PathBuf::from(r"C:\Users\me\Desktop"),
        kind: PlaceKind::Folder(KnownFolder::Desktop),
    });
    store.update(cx, |s, cx| {
        s.update(
            |st| st.language = crate::settings::Language::of("fr").unwrap(),
            cx,
        );
    });
    wait_until(cx, &view, "the name in the new language", |v| {
        v.places.iter().any(|p| p.label == "Bureau")
    });
}

/// #1667: Home's network cards tell how full a mapped drive is, as the sidebar does; one whose
/// server hasn't told has its name only.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn home_tells_how_full_a_network_drive_is(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (free, total) = (3 << 30, 8 << 30);
    for (letter, space) in [("P", Some((free, total))), ("S", None)] {
        shell.extra_places.lock().push(Place {
            label: format!("share ({letter}:)"),
            path: PathBuf::from(format!(r"{letter}:\")),
            kind: PlaceKind::Drive {
                remote: true,
                space,
            },
        });
    }
    let (_ws, cx) = setup_workspace_with(cx, fs, shell, r"C:\t");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    let cards = loop {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let cards: Vec<String> = screen::Screen::read(cx)
            .in_order()
            .into_iter()
            .filter(|n| n.role() == "Button" && n.element().contains("\"home-net\""))
            .map(|n| n.label().to_owned())
            .collect();
        if cards.len() == 2 {
            break cards;
        }
        assert!(Instant::now() < deadline, "Home lists {cards:?}");
        std::thread::sleep(Duration::from_millis(10));
    };
    let told = t!(
        "home.space",
        free = arke_core::format::format_size(free),
        total = arke_core::format::format_size(total)
    )
    .into_owned();
    assert!(cards[0].contains(&told), "{cards:?}, {told}");
    assert!(
        cards[1].contains("(S:)") && !cards[1].contains(','),
        "{cards:?}"
    );
}

/// #1713: Home's drives list the phones too, after the drives as This PC does, and a phone
/// plugged in or pulled out while Home is open comes and goes with the same reload the sidebar
/// takes (no polling).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_lists_phones_with_the_drives_and_follows_them(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    // The fake shell lists no drive of its own.
    shell.extra_places.lock().push(Place {
        label: "Local Disk (C:)".into(),
        path: PathBuf::from(r"C:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    // The drive cards as Home lists them, by name.
    let cards = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::Screen::read(cx)
            .in_order()
            .into_iter()
            .filter(|n| n.role() == "Button" && n.element().contains("\"home-drive\""))
            .map(|n| n.label().split(", ").next().unwrap_or_default().to_owned())
            .collect()
    };
    let wait = |cx: &mut VisualTestContext, what: &str, want: &dyn Fn(&[String]) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let now = cards(cx);
            if want(&now) {
                return now;
            }
            assert!(Instant::now() < deadline, "{what}: Home lists {now:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let drives = wait(cx, "the drives", &|now| !now.is_empty());
    assert!(!drives.iter().any(|name| name == "Pixel 9"), "{drives:?}");

    shell.extra_places.lock().push(Place {
        label: "Pixel 9".into(),
        path: PathBuf::from("mtp://pixel"),
        kind: PlaceKind::Phone,
    });
    cx.cx.update(crate::workspace::reload_places_everywhere);
    let with = wait(cx, "the phone", &|now| now.iter().any(|n| n == "Pixel 9"));
    assert_eq!(with.last().map(String::as_str), Some("Pixel 9"), "{with:?}");
    assert_eq!(
        with[..with.len() - 1],
        drives[..],
        "the drives stay as they were"
    );

    shell
        .extra_places
        .lock()
        .retain(|p| p.kind != PlaceKind::Phone);
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait(cx, "the phone gone", &|now| {
        !now.iter().any(|n| n == "Pixel 9")
    });
}

fn change_settings(
    cx: &mut VisualTestContext,
    f: impl FnOnce(&mut crate::settings::Settings) + 'static,
) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
    });
    cx.run_until_parked();
}

/// What the sidebar's tree lists under `dir` now, once it was listed.
fn tree_children(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    dir: &Path,
) -> Option<Vec<PathBuf>> {
    ws.update(cx, |ws, cx| {
        let tree = ws.sidebar().read(cx).tree();
        tree.children(dir).cloned().flatten().map(|l| l.to_vec())
    })
}

/// Waits until the sidebar's tree lists exactly `want` under `dir`.
fn wait_tree(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    dir: &Path,
    want: &[PathBuf],
    what: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let have = tree_children(ws, cx, dir);
        if have.as_deref() == Some(want) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: the tree lists {have:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Clicks the chevron of the pinned folder `path`, once its row is drawn.
fn expand_pinned(cx: &mut VisualTestContext, path: &Path) {
    let chevron: &'static str = format!("fchev-0-{}", path.display()).leak();
    let deadline = Instant::now() + Duration::from_secs(20);
    while cx.debug_bounds(chevron).is_none() {
        assert!(Instant::now() < deadline, "{chevron} never drawn");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    click_drawn(cx, chevron);
}

/// #1570: the sidebar's tree lists what the file list does: a hidden folder shows once "Show
/// hidden items" is on, while the tree is open, and goes again when it is turned off.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_sidebar_tree_follows_show_hidden_items(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("b")]);
    fs.insert_dir(
        r"C:\p\b",
        vec![
            dir("x"),
            arke_core::Entry::new("h", arke_core::EntryKind::Dir, 0, None, 0x2),
        ],
    );
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    wait_until(cx, &view, "sidebar", |v| !v.places.is_empty());
    let b = PathBuf::from(r"C:\p\b");
    let pin = b.clone();
    change_settings(cx, move |st| st.pinned = vec![pin]);
    expand_pinned(cx, &b);
    wait_tree(&ws, cx, &b, &[b.join("x")], "hidden folders stay out");

    change_settings(cx, |st| st.show_hidden = true);
    wait_tree(&ws, cx, &b, &[b.join("h"), b.join("x")], "shown");

    change_settings(cx, |st| st.show_hidden = false);
    wait_tree(&ws, cx, &b, &[b.join("x")], "hidden again");
}

/// #1585: a pinned folder without subfolders has no expand arrow from the start, not only after
/// it was opened once in this window.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_pinned_folder_without_subfolders_has_no_arrow_from_the_start(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("a"), dir("b")]);
    fs.insert_dir(r"C:\p\a", vec![file("f.txt", 1)]);
    fs.insert_dir(r"C:\p\b", vec![dir("x")]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    wait_until(cx, &view, "sidebar", |v| !v.places.is_empty());
    let (a, b) = (PathBuf::from(r"C:\p\a"), PathBuf::from(r"C:\p\b"));
    let pins = vec![a.clone(), b.clone()];
    change_settings(cx, move |st| st.pinned = pins);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ws.update(cx, |ws, cx| ws.sidebar().read(cx).tree().is_leaf(&a)) {
        assert!(
            Instant::now() < deadline,
            "the pinned folder with only a file in it still has its arrow"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !ws.update(cx, |ws, cx| ws.sidebar().read(cx).tree().is_leaf(&b)),
        "a folder with a subfolder keeps it"
    );
}

/// Discussion #1506: a folder opened from Home has nothing selected. The folder the pane had
/// under Home (the user's, in a new window) is not one the new folder was entered from, so it
/// isn't selected the way going up selects the folder left.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_opened_from_home_selects_nothing(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a"), dir("b")]);
    fs.insert_dir(r"C:\w\a", vec![file("f.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w\a");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w\a"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
    open_home(cx, false);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\w"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    let selected = view.update(cx, |v, _| selected_names(v));
    assert!(selected.is_empty(), "{selected:?} is selected");
}

/// A folder opened from Home that can't be listed (a phone that doesn't answer, a server that is
/// away) leaves Home where it was, with the reason on it: the folder under Home was never gone
/// to, and the history has no step for it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_that_fails_to_open_from_home_leaves_home(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("a")]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    open_home(cx, false);
    assert!(cx.debug_bounds("home-path-row").is_some(), "Home opens");
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\gone\deep"), NavKind::New, cx);
    });
    wait_until(cx, &view, "the failure", |v| v.error.is_some());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("home-path-row").is_some(),
        "Home is still here"
    );
    view.update(cx, |v, _| {
        assert_eq!(v.page(), Some(arke_core::NavPage::Home));
        assert_eq!(
            v.history_menu(true),
            [arke_core::Location::Folder(PathBuf::from(r"C:\w"))]
        );
    });
}

/// #2316: a disc drive opened from Home does what File Explorer's This PC does: runs the program
/// the disc names (its default command), and Home stays; a disc that names none opens.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_disc_that_names_a_program_runs_it_from_home(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![file("a.txt", 1)]);
    fs.insert_dir(r"E:\", vec![file("autorun.inf", 1)]);
    fs.insert_dir(r"F:\", vec![file("song.mp3", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.autorun_discs.lock().push(PathBuf::from(r"E:\"));
    // The fake shell lists no drive of its own.
    for (label, root) in [("Setup (E:)", r"E:\"), ("Songs (F:)", r"F:\")] {
        shell.extra_places.lock().push(Place {
            label: label.into(),
            path: PathBuf::from(root),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        });
    }
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    // Presses the drive card `label` on Home, once Home lists it.
    let press = |cx: &mut VisualTestContext, label: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let id = screen::Screen::read(cx)
                .in_order()
                .into_iter()
                .find(|n| n.element().contains("\"home-drive\"") && n.label() == label)
                .map(|n| n.id());
            if let Some(id) = id {
                cx.simulate_a11y_action(id, gpui::AccessibleAction::Click);
                cx.run_until_parked();
                return;
            }
            assert!(Instant::now() < deadline, "Home doesn't list {label}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    press(cx, "Setup (E:)");
    let deadline = Instant::now() + Duration::from_secs(20);
    while shell.discs_run.lock().is_empty() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "the disc's program was not run");
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    assert!(cx.debug_bounds("home-path-row").is_some(), "Home stays");

    // An optical drive whose disc names nothing (its default is to open it) opens in Arke.
    shell.optical_drives.lock().push(PathBuf::from(r"F:\"));
    press(cx, "Songs (F:)");
    wait_until(cx, &view, "the disc opens", loaded(r"F:\"));
    assert_eq!(*shell.discs_run.lock(), [PathBuf::from(r"E:\")]);
}
