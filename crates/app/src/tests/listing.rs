// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: listing a folder: loading, sorting, watching, selection and keyboard moves.

use super::*;

/// A permanently hung network share never blocks the UI: you can navigate elsewhere right away,
/// and the stale request returning later doesn't overwrite the current view.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn hung_network_share_never_blocks_ui(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 3);
    fs.insert_many(r"C:\other", 5);
    fs.insert_many(r"\\dead\share", 10);
    fs.hang(r"\\dead\share");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\home");
    wait_until(cx, &view, "load C:\\home", loaded(r"C:\home"));

    let t = Instant::now();
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\dead\share"), NavKind::New, cx);
    });
    cx.run_until_parked();
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "navigation blocked the UI"
    );
    view.update(cx, |v, _| {
        assert!(
            !v.show_loading,
            "loading state should not show within 150 ms"
        );
    });
    // Advance the fake clock to fire the loading timer.
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        assert_eq!(v.display_path(), Some(Path::new(r"\\dead\share")));
        assert!(v.show_loading, "loading state should show");
        assert_eq!(v.current_path(), Some(Path::new(r"C:\home")));
        // The bar doesn't give C:\home's item count as the share's.
        assert_eq!(v.info_parts(cx), [t!("info.loading").into_owned()]);
    });

    // While hung, navigate elsewhere via the path bar using the keyboard.
    cx.dispatch_action(FocusPathBar);
    cx.run_until_parked();
    assert!(super::path_bar::editing_path(cx));
    cx.simulate_input(r"C:\other");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "load C:\\other", loaded(r"C:\other"));
    view.update(cx, |v, _| {
        assert_eq!(names(v).len(), 5);
        assert!(!v.show_loading);
    });
    assert!(!super::path_bar::editing_path(cx));

    // Release the hung share: the result is stale and must be dropped.
    fs.release_all();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    view.update(cx, |v, _| {
        assert_eq!(v.current_path(), Some(Path::new(r"C:\other")));
        assert_eq!(
            v.history
                .back_target()
                .and_then(arke_core::Location::as_folder),
            Some(Path::new(r"C:\home"))
        );
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn keyboard_navigation_typeahead_and_history(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\root",
        vec![
            dir("docs"),
            file("alpha.txt", 1),
            file("beta.txt", 1),
            file("bravo.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\root\docs", vec![file("inner.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\root");
    wait_until(cx, &view, "load C:\\root", loaded(r"C:\root"));
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        ["docs", "alpha.txt", "beta.txt", "bravo.txt"]
    );

    cx.simulate_keystrokes("down");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("docs")
    );

    // Type to jump to a matching file.
    cx.simulate_keystrokes("b r");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("bravo.txt")
    );

    cx.simulate_keystrokes("home enter");
    wait_until(cx, &view, "enter docs", loaded(r"C:\root\docs"));

    // Backspace goes up and selects the folder we came from.
    cx.simulate_keystrokes("backspace");
    wait_until(cx, &view, "back to root", loaded(r"C:\root"));
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("docs")
    );

    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back to docs", loaded(r"C:\root\docs"));
    cx.simulate_keystrokes("alt-right");
    wait_until(cx, &view, "forward to root", loaded(r"C:\root"));

    // The Browser Back and Forward keys (and what gesture software sends for them, which the
    // window delivers as the same keys) go back and forward too (#472).
    cx.simulate_keystrokes("back");
    wait_until(cx, &view, "browser back to docs", loaded(r"C:\root\docs"));
    cx.simulate_keystrokes("forward");
    wait_until(cx, &view, "browser forward to root", loaded(r"C:\root"));
}

/// The list takes text input for input methods; a letter typed without one is still taken once,
/// by the key, not again as the character Windows makes of it (with "bb" it would cycle on to
/// bravo.txt).
#[gpui::test]
fn a_typed_letter_counts_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\once",
        vec![
            file("alpha.txt", 1),
            file("beta.txt", 1),
            file("bravo.txt", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\once");
    wait_until(cx, &view, "load", loaded(r"C:\once"));
    cx.simulate_keystrokes("b");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("beta.txt")
    );
}

/// Space arriving as a character, as remote desktop tools send typed keys: outside a name being
/// typed it does what the Space key does (Quick Look); inside one it is a letter of the name.
#[gpui::test]
fn a_space_typed_as_a_character_opens_quick_look(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\remote",
        vec![file("a b.txt", 1), file("a c.txt", 1), file("notes.txt", 1)],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\remote");
    wait_until(cx, &view, "load", loaded(r"C:\remote"));
    cx.simulate_keystrokes("down");
    let typed = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.replace_text_in_range(None, text, window, cx));
        });
        cx.run_until_parked();
    };
    let space = |cx: &mut VisualTestContext| typed(cx, " ");
    // A remote desktop sends Space as the character: it is the Space key, Quick Look.
    space(cx);
    assert!(
        view.update(cx, |v, _| v.quick_look.open),
        "Quick Look opens"
    );
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    // So is the wide one that an input method makes in full-width typing (#2790).
    typed(cx, "\u{3000}");
    assert!(view.update(cx, |v, _| v.quick_look.open), "the wide space");
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look.open));
    // Inside a name being typed it is a letter of the name.
    cx.simulate_keystrokes("a");
    space(cx);
    cx.simulate_keystrokes("c");
    assert!(!view.update(cx, |v, _| v.quick_look.open), "no Quick Look");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("a c.txt")
    );
}

/// With an input method (Chinese, Japanese): nothing is selected while it composes, and what it
/// composes shows in a box under the cursor item; the text it commits selects as typed letters do.
#[gpui::test]
fn an_input_method_selects_on_commit(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\ime",
        vec![
            file("alpha.txt", 1),
            file("beta.txt", 1),
            file("\u{6587}\u{6863}.txt", 1),
            file("\u{7167}\u{7247}.jpg", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\ime");
    wait_until(cx, &view, "load", loaded(r"C:\ime"));
    cx.simulate_keystrokes("down");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(0));
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("alpha.txt")
    );
    assert!(cx.debug_bounds("list-ime-composition").is_none());

    // Composing "wendang": the cursor stays, the box shows under its row.
    for typed in ["w", "wen", "wendang"] {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.replace_and_mark_text_in_range(None, typed, None, window, cx);
            });
        });
        cx.run_until_parked();
    }
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("alpha.txt"),
        "nothing jumps while composing"
    );
    let row = cx.debug_bounds("row-0").expect("the cursor row is drawn");
    let shown = cx
        .debug_bounds("list-ime-composition")
        .expect("the composition is shown");
    assert!(
        shown.top() >= row.bottom() - gpui::px(1.) && shown.top() <= row.bottom() + gpui::px(1.),
        "under the cursor row: {shown:?}, row {row:?}"
    );
    assert!(shown.left() >= row.left() - gpui::px(1.) && shown.left() <= row.left() + gpui::px(1.));

    // Committed: the type-ahead takes the text, and the box goes.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.replace_text_in_range(None, "\u{6587}\u{6863}", window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("\u{6587}\u{6863}.txt")
    );
    assert!(cx.debug_bounds("list-ime-composition").is_none());

    // Given up (Esc in the input method): nothing selected, nothing left shown.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.replace_and_mark_text_in_range(None, "zhao", None, window, cx);
            v.replace_and_mark_text_in_range(None, "", None, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("list-ime-composition").is_none());
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("\u{6587}\u{6863}.txt")
    );
}

/// A character the list's keys leave (a letter typed with AltGr, as on a Polish keyboard) comes
/// to the list's text input, as Windows sends it, and selects by type-ahead.
#[gpui::test]
fn a_character_the_keys_leave_reaches_type_ahead(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\altgr",
        vec![
            file("alpha.txt", 1),
            file("\u{142}\u{f3}d\u{17a}.txt", 1),
            file("zeta.txt", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\altgr");
    wait_until(cx, &view, "load", loaded(r"C:\altgr"));
    cx.simulate_keystrokes("ctrl-alt-l->\u{142}");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("\u{142}\u{f3}d\u{17a}.txt")
    );
}

/// Typing what no name starts with plays the system's default sound, as in File Explorer (#1693):
/// once per key, not while a name matches, not for a key held down, and not for what is typed into
/// the filter and search boxes.
#[gpui::test]
fn a_key_no_name_matches_beeps(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\beep", vec![file("alpha.txt", 1), file("beta.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\beep");
    wait_until(cx, &view, "load", loaded(r"C:\beep"));
    let beeps = || shell.beeps.load(Ordering::Relaxed);

    cx.simulate_keystrokes("b");
    assert_eq!(beeps(), 0, "beta.txt matches");
    cx.simulate_keystrokes("x");
    assert_eq!(beeps(), 1, "nothing starts with it");
    cx.simulate_keystrokes("y");
    assert_eq!(beeps(), 2, "nor with another key after it");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("beta.txt"),
        "the selection stays"
    );
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "y".into(),
            key_char: Some("y".into()),
        },
        is_held: true,
        prefer_character_input: false,
    });
    assert_eq!(beeps(), 2, "one press is one sound");
    // Alt+Left sent as the number pad's 4: letting go of Alt makes a character (#2719).
    cx.simulate_alt_code_text("\u{2666}");
    assert_eq!(beeps(), 2, "nobody typed it");
    cx.simulate_input_method_text("\u{2666}", false);
    assert_eq!(beeps(), 3, "typed, it is a name nothing has");

    cx.dispatch_action(FocusFilter);
    cx.simulate_input("zz");
    cx.run_until_parked();
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("zz");
    cx.run_until_parked();
    assert_eq!(beeps(), 3, "the boxes take any text");
}

#[gpui::test]
fn sorting_happens_in_background_and_keeps_selection(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\s",
        vec![file("a.txt", 30), file("b.txt", 10), file("c.txt", 20)],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_keystrokes("a");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("a.txt")
    );

    let spec = SortSpec::by(SortColumn::Size, true, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "sort by size", |v| {
        v.model.as_ref().is_some_and(|m| m.sorted_by == spec)
    });
    view.update(cx, |v, _| {
        assert_eq!(names(v), ["b.txt", "c.txt", "a.txt"]);
        assert_eq!(selected_name(v).as_deref(), Some("a.txt"));
    });
}

#[gpui::test]
fn watcher_changes_update_list_incrementally(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\w");
    fs.insert_dir(dir_path, vec![file("a.txt", 1), file("c.txt", 1)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(dir_path) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    let reads_before = fs.read_dir_calls();

    fs.add_file(dir_path, "b.txt", 1);
    fs.remove(dir_path, "c.txt");
    fs.emit_changed(dir_path, &["b.txt", "c.txt"]);
    wait_until(cx, &view, "incremental update", |v| {
        names(v) == ["a.txt", "b.txt"]
    });
    assert_eq!(
        fs.read_dir_calls(),
        reads_before,
        "a small change should not relist the folder"
    );
}

/// A watcher that lost changes (its buffer overflowed while thousands of files arrived) makes the
/// folder list again, and the new listing is watched too.
#[gpui::test]
fn lost_watch_changes_relist_the_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\x");
    fs.insert_many(dir_path, 3);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    let watching = |fs: &FakeFs| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while fs.watcher_count(dir_path) == 0 {
            assert!(Instant::now() < deadline, "watcher did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    watching(&fs);
    for i in 0..5000 {
        fs.add_file(dir_path, &format!("extracted-{i:04}.txt"), 1);
    }
    fs.emit(dir_path, &arke_core::fs::WatchEvent::Rescan);
    wait_until(cx, &view, "relisted", |v| names(v).len() == 5003);
    watching(&fs);
    fs.add_file(dir_path, "later.txt", 1);
    fs.emit_changed(dir_path, &["later.txt"]);
    wait_until(cx, &view, "still watched", |v| {
        names(v).iter().any(|n| n == "later.txt")
    });
}

/// Many changes in a large folder are merged into the list in the background instead of listing
/// the whole folder again.
#[gpui::test]
fn many_changes_in_a_large_folder_merge_without_relisting(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let big = Path::new(r"C:\big");
    fs.insert_many(big, 100_000);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\big");
    wait_until(cx, &view, "load", loaded(r"C:\big"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(big) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    let reads_before = fs.read_dir_calls();
    let added: Vec<String> = (0..60).map(|i| format!("a-new-{i:02}.txt")).collect();
    for name in &added {
        fs.add_file(big, name, 1);
    }
    let gone = ["file_000000.txt", "file_050000.txt"];
    for name in gone {
        fs.remove(big, name);
    }
    let changed: Vec<&str> = added
        .iter()
        .map(String::as_str)
        .chain(gone.iter().copied())
        .collect();
    fs.emit_changed(big, &changed);
    wait_until(cx, &view, "changes merged", |v| {
        v.model.as_ref().is_some_and(|m| {
            m.entries.len() == 100_000 + 60 - 2
                && &*m.entries[0].name == "a-new-00.txt"
                && m.index_of("file_050000.txt").is_none()
        })
    });
    assert_eq!(
        fs.read_dir_calls(),
        reads_before,
        "62 changes in 100,000 items should not relist the folder"
    );
    // In order: the merge keeps the list sorted.
    view.update(cx, |v, _| {
        let m = v.model.as_ref().unwrap();
        let spec = m.sorted_by;
        assert!(
            m.entries
                .windows(2)
                .all(|w| spec.compare(&w[0], &w[1]).is_lt())
        );
    });
}

#[gpui::test]
fn failed_navigation_keeps_current_directory(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 2);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\home");
    wait_until(cx, &view, "load", loaded(r"C:\home"));

    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\missing"), NavKind::New, cx);
    });
    wait_until(cx, &view, "error shown", |v| v.error.is_some());
    wait_until(cx, &view, "back in the original folder", loaded(r"C:\home"));
    view.update(cx, |v, _| {
        assert_eq!(names(v).len(), 2);
        assert!(
            !v.history.can_go_back(),
            "failed navigation should not enter history"
        );
    });
    // The watcher should restart.
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(Path::new(r"C:\home")) == 0 {
        assert!(Instant::now() < deadline, "watcher did not restart");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn opening_files_and_loading_places_run_off_ui_thread(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\home", vec![file("readme.md", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\home");
    wait_until(cx, &view, "load", loaded(r"C:\home"));
    wait_until(cx, &view, "sidebar", |v| !v.places.is_empty());

    cx.simulate_keystrokes("down enter");
    let deadline = Instant::now() + Duration::from_secs(20);
    while shell.opened.lock().is_empty() {
        assert!(Instant::now() < deadline, "file was not opened");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        shell.opened.lock().as_slice(),
        [PathBuf::from(r"C:\home\readme.md")]
    );
}

/// A file opens in the view's order, so Photos' previous and next follow Arke's sort.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn opened_files_carry_the_view_sort(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\home", vec![file("a.png", 1), file("b.png", 2)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\home");
    wait_until(cx, &view, "load", loaded(r"C:\home"));
    let spec = SortSpec::by(SortColumn::Size, false, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "sorted", |v| {
        v.model.as_ref().is_some_and(|m| m.sorted_by == spec)
    });

    cx.simulate_keystrokes("down enter");
    wait_shell("file opened", || !shell.opened.lock().is_empty());
    assert_eq!(
        shell.opened.lock().as_slice(),
        [PathBuf::from(r"C:\home\b.png")]
    );
    assert_eq!(shell.opened_sorts.lock().as_slice(), [Some(spec)]);
}

/// 100k items: the list only builds visible rows.
#[gpui::test]
fn large_directory_loads(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\big", 100_000);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\big");
    wait_until(cx, &view, "load 100k items", loaded(r"C:\big"));
    assert_eq!(view.update(cx, |v, _| names(v).len()), 100_000);
    cx.simulate_keystrokes("end");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("file_099999.txt")
    );
}

/// Regression: CJK file names (sharing a UTF-8 lead byte) used to make sorting panic.
#[gpui::test]
fn chinese_file_names_sort_without_panic(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\zh",
        vec![
            file("報表_10.xlsx", 1),
            file("報告_2.docx", 1),
            file("報告_10.docx", 1),
            file("照片.png", 1),
            dir("專案"),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\zh");
    wait_until(cx, &view, "load", loaded(r"C:\zh"));
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        [
            "專案",
            "報告_2.docx",
            "報告_10.docx",
            "報表_10.xlsx",
            "照片.png"
        ]
    );
}

#[gpui::test]
fn multi_select_survives_sort_and_watcher(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir_path = Path::new(r"C:\m");
    fs.insert_dir(
        dir_path,
        vec![
            file("a.txt", 40),
            file("b.txt", 30),
            file("c.txt", 20),
            file("d.txt", 10),
        ],
    );
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));

    cx.simulate_keystrokes("down shift-down shift-down");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt", "c.txt"]
    );
    // Ctrl+Space deselects c under the cursor.
    cx.simulate_keystrokes("ctrl-space");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );
    // Ctrl+Alt+Space does the same, for where Ctrl+Space is the input method's (#944).
    cx.simulate_keystrokes("ctrl-alt-space");
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 3);
    cx.simulate_keystrokes("ctrl-alt-space");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt"]
    );

    // Selection survives sorting by size (tracked by name).
    let spec = SortSpec::by(SortColumn::Size, true, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "sort by size", |v| {
        v.model.as_ref().is_some_and(|m| m.sorted_by == spec)
    });
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["b.txt", "a.txt"]
    );

    // Deleted items leave the selection.
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(dir_path) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    fs.remove(dir_path, "a.txt");
    fs.emit_changed(dir_path, &["a.txt"]);
    wait_until(cx, &view, "update after delete", |v| names(v).len() == 3);
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 1);

    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(view.update(cx, |v, _| v.selection.len()), 3);
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
}

/// D#1160: Ctrl+arrows, Ctrl+Home and Ctrl+End move the cursor and leave the selection as it is,
/// so Ctrl+Space can pick items that aren't next to each other from the keyboard.
#[gpui::test]
fn ctrl_arrows_move_the_cursor_without_selecting(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        Path::new(r"C:\c"),
        vec![
            file("a.txt", 1),
            file("b.txt", 1),
            file("c.txt", 1),
            file("d.txt", 1),
            file("e.txt", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));

    cx.simulate_keystrokes("down");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
    cx.simulate_keystrokes("ctrl-down ctrl-down");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(2));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
    // Ctrl+Space picks the item the cursor is on, and only it.
    cx.simulate_keystrokes("ctrl-space");
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "c.txt"]
    );
    cx.simulate_keystrokes("ctrl-end");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(4));
    cx.simulate_keystrokes("ctrl-up");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(3));
    cx.simulate_keystrokes("ctrl-home ctrl-up");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(0));
    // Ctrl+Left and Ctrl+Right do nothing in the details view.
    cx.simulate_keystrokes("ctrl-right ctrl-left");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(0));
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "c.txt"]
    );
    // A plain arrow goes on from the cursor and selects as before.
    cx.simulate_keystrokes("ctrl-down down");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["c.txt"]);
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(2));
}

/// The profile folder under This PC is named after the account, so it isn't a second "Home".
#[cfg(windows)]
#[test]
fn profile_folder_is_named_after_the_account() {
    assert_eq!(
        crate::platform::sys::profile_label(Path::new(r"C:\Users\alex.CONTOSO")),
        "alex.CONTOSO"
    );
    assert_eq!(
        crate::platform::sys::profile_label(Path::new(r"C:\")),
        t!("place.profile")
    );
}

/// A start folder that can't be opened shows an error page instead of a toast. The path bar and
/// tab title keep the location, and going up works.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn missing_start_folder_shows_error_state(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\home\missing");
    wait_until(cx, &view, "error page", |v| v.failed.is_some());
    view.update(cx, |v, _| {
        assert!(
            v.error.is_none(),
            "no toast when there is no folder to fall back to"
        );
        assert_eq!(v.display_path(), Some(Path::new(r"C:\home\missing")));
        assert_eq!(v.tab_title().as_ref(), "missing");
    });
    cx.simulate_keystrokes("alt-up");
    wait_until(cx, &view, "up one level", loaded(r"C:\home"));
    assert!(view.update(cx, |v, _| v.failed.is_none()));
}

/// A drive that can't be listed because BitLocker has it locked gets Unlock on its error page in
/// place of Retry; it asks Windows' own dialog, and the drive opens once it can be listed (#623).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_locked_drive_page_has_unlock(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let shell = Arc::new(FakeShell::default());
    shell.locked_drives.lock().push(PathBuf::from(r"E:\"));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"E:\");
    wait_until(cx, &view, "unlock offered", |v| {
        v.failed.is_some()
            && matches!(
                v.error_action,
                Some(crate::explorer::ErrorAction::Unlock(_))
            )
    });
    // The drive can be listed once the dialog is done.
    fs.insert_many(r"E:\", 2);
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    wait_until(cx, &view, "the drive opens", loaded(r"E:\"));
    assert_eq!(*shell.unlocks_asked.lock(), [PathBuf::from(r"E:\")]);
    view.update(cx, |v, _| {
        assert!(v.failed.is_none() && v.error_action.is_none());
    });
}

/// A drive Windows can't read (an unformatted stick) says why on its page, not just that opening
/// failed (#1516).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_unformatted_drive_says_why_on_its_page(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let shell = Arc::new(FakeShell::default());
    shell
        .broken_drives
        .lock()
        .push((PathBuf::from(r"E:\"), crate::shell::DriveFault::Unformatted));
    let (view, cx) = setup(cx, fs, shell, r"E:\");
    wait_until(cx, &view, "the reason", |v| {
        v.failed
            .as_ref()
            .is_some_and(|f| f.reason == t!("error.drive_unformatted"))
    });
    // Try again is the page's action; Format sits beside it.
    view.update(cx, |v, _| {
        assert!(matches!(
            v.error_action,
            Some(crate::explorer::ErrorAction::BrokenDrive(_))
        ));
    });
}

/// A locked drive opened from another folder lands on the drive's own page with Unlock, instead
/// of staying on the folder it was opened from; the step is in the history (#623).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_locked_drive_opened_from_a_folder_lands_on_its_page(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let shell = Arc::new(FakeShell::default());
    shell.locked_drives.lock().push(PathBuf::from(r"E:\"));
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\home");
    wait_until(cx, &view, "load", loaded(r"C:\home"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"E:\"), NavKind::New, cx);
    });
    wait_until(cx, &view, "unlock offered", |v| {
        v.failed.is_some()
            && matches!(
                v.error_action,
                Some(crate::explorer::ErrorAction::Unlock(_))
            )
    });
    view.update(cx, |v, _| {
        assert!(v.current_path().is_none(), "the old folder is not shown");
        assert_eq!(v.display_path(), Some(Path::new(r"E:\")));
        assert!(v.error.is_none(), "the page says it, not a toast");
        assert!(v.can_go(true), "the step is in the history");
    });
    // Back returns to the folder it was opened from.
    view.update(cx, |v, cx| assert!(v.go_to_history(true, 1, cx)));
    wait_until(cx, &view, "back", loaded(r"C:\home"));
}

/// A drive that fails to open and is not locked leaves the pane on its folder with a message, and
/// the folder is listed again as before.
#[gpui::test]
fn a_drive_that_is_not_locked_keeps_the_folder_shown(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\home");
    wait_until(cx, &view, "load", loaded(r"C:\home"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"E:\"), NavKind::New, cx);
    });
    wait_until(cx, &view, "message", |v| v.error.is_some());
    wait_until(cx, &view, "folder listed again", loaded(r"C:\home"));
    view.update(cx, |v, _| {
        assert!(v.failed.is_none());
        assert_eq!(v.current_path(), Some(Path::new(r"C:\home")));
    });
}

/// A folder whose permissions refuse the user, set up in the fake shell; the fake file system
/// doesn't have it until the test says it is open (#1085).
fn refused_folder(
    access: crate::shell::FolderAccess,
    answer: Option<crate::shell::AccessGrant>,
) -> (Arc<FakeFs>, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let shell = Arc::new(FakeShell::default());
    shell
        .folder_access
        .lock()
        .push((PathBuf::from(r"C:\home\locked"), access));
    *shell.access_answer.lock() = answer;
    (fs, shell)
}

fn offers_access(v: &crate::explorer::Explorer, asking: bool) -> bool {
    matches!(
        &v.error_action,
        Some(crate::explorer::ErrorAction::GetAccess { asking: a, .. }) if *a == asking
    )
}

/// #1085: the page of a folder whose permissions refuse the user offers "Get access
/// permanently…"; approved, the folder opens.
#[gpui::test]
fn a_refused_folder_page_offers_permanent_access(cx: &mut TestAppContext) {
    let (fs, shell) = refused_folder(crate::shell::FolderAccess::Grantable, None);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\home\locked");
    wait_until(cx, &view, "access offered", |v| {
        v.failed.is_some() && offers_access(v, false)
    });
    // Its permissions let the user in once approved.
    fs.insert_many(r"C:\home\locked", 2);
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    wait_until(cx, &view, "the folder opens", loaded(r"C:\home\locked"));
    assert_eq!(
        *shell.access_asked.lock(),
        [PathBuf::from(r"C:\home\locked")]
    );
    view.update(cx, |v, _| {
        assert!(v.failed.is_none() && v.error_action.is_none());
    });
}

/// Retry stays beside "Get access permanently…": a folder whose permissions changed elsewhere
/// opens with it, and nothing is asked of the system.
#[gpui::test]
fn a_refused_folder_page_keeps_retry(cx: &mut TestAppContext) {
    let (fs, shell) = refused_folder(crate::shell::FolderAccess::Grantable, None);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\home\locked");
    wait_until(cx, &view, "access offered", |v| {
        v.failed.is_some() && offers_access(v, false)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let access = cx
        .debug_bounds("failed-get-access")
        .expect("Continue drawn");
    let note = cx
        .debug_bounds("failed-access-note")
        .expect("what it does, under it");
    let retry = cx.debug_bounds("failed-reload").expect("Retry drawn");
    assert!(
        note.bottom() <= access.top() && retry.left() > access.right(),
        "what is needed above, then Continue and Retry side by side: {note:?} {access:?} {retry:?}"
    );
    fs.insert_many(r"C:\home\locked", 2);
    cx.simulate_click(retry.center(), gpui::Modifiers::none());
    wait_until(cx, &view, "the folder opens", loaded(r"C:\home\locked"));
    assert!(shell.access_asked.lock().is_empty(), "nothing asked");
}

/// #1675: with "double-click empty space to go up" on, pressing Retry twice quickly is two presses
/// on a button, not a double click on empty space: the page stays on its folder.
#[gpui::test]
fn a_quick_second_press_on_retry_does_not_go_up(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    let (fs, shell) = refused_folder(crate::shell::FolderAccess::Grantable, None);
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\home\locked");
    wait_until(cx, &view, "access offered", |v| {
        v.failed.is_some() && offers_access(v, false)
    });
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.double_click_up = true, cx));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let retry = cx
        .debug_bounds("failed-reload")
        .expect("Retry drawn")
        .center();
    fs.hang(r"C:\home\locked");
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: retry,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: retry,
            modifiers: Modifiers::none(),
            click_count,
        });
        // While the folder is read again the page and its button are gone, so the second press lands
        // on empty space.
        if click_count == 1 {
            wait_until(cx, &view, "reads it again", |v| v.failed.is_none());
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("failed-reload"),
                None,
                "no button meanwhile"
            );
        }
    }
    fs.release_all();
    // Going up would list the parent, and the page wouldn't come back.
    wait_until(cx, &view, "refused as before", |v| {
        v.failed.is_some() && offers_access(v, false)
    });
}

/// A "no" at the system's prompt changes nothing: the page stays, and so does the button, to be
/// pressed again.
#[gpui::test]
fn a_no_at_the_prompt_keeps_the_offer(cx: &mut TestAppContext) {
    let (fs, shell) = refused_folder(
        crate::shell::FolderAccess::Grantable,
        Some(crate::shell::AccessGrant::Declined),
    );
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\home\locked");
    wait_until(cx, &view, "access offered", |v| offers_access(v, false));
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    wait_until(cx, &view, "offered again", |v| {
        offers_access(v, false) && v.notice.text.is_some()
    });
    view.update(cx, |v, _| assert!(v.failed.is_some()));
    assert_eq!(shell.access_asked.lock().len(), 1);
}

/// One of the folders Windows keeps to itself gets no button: its page says whose it is.
#[gpui::test]
fn windows_own_folder_says_so_without_a_button(cx: &mut TestAppContext) {
    let (fs, shell) = refused_folder(crate::shell::FolderAccess::Protected, None);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\home\locked");
    wait_until(cx, &view, "says so", |v| {
        v.failed
            .as_ref()
            .is_some_and(|f| f.reason == t!("error.folder_protected"))
    });
    view.update(cx, |v, _| assert!(v.error_action.is_none()));
    assert!(shell.access_asked.lock().is_empty());
}

/// Opened from another folder, the error toast offers it; the pane stays on its folder until it
/// is pressed.
#[gpui::test]
fn a_refused_folder_opened_from_a_folder_offers_access_in_the_toast(cx: &mut TestAppContext) {
    let (fs, shell) = refused_folder(crate::shell::FolderAccess::Grantable, None);
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\home");
    wait_until(cx, &view, "load", loaded(r"C:\home"));
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\home\locked"), NavKind::New, cx);
    });
    wait_until(cx, &view, "offered in the toast", |v| {
        v.error.is_some() && offers_access(v, false)
    });
    wait_until(cx, &view, "folder listed again", loaded(r"C:\home"));
    fs.insert_many(r"C:\home\locked", 1);
    cx.update(|window, cx| view.update(cx, |v, cx| v.run_error_action(window, cx)));
    wait_until(cx, &view, "the folder opens", loaded(r"C:\home\locked"));
}

/// Double-clicking empty space goes up a level when the setting is on.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn double_click_on_empty_space_goes_up_when_enabled(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("child")]);
    fs.insert_many(r"C:\p\child", 2);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p\child");
    wait_until(cx, &view, "load", loaded(r"C:\p\child"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let blank = point(bounds.left() + px(200.), bounds.top() + row * 6.);
    let double_click = |cx: &mut VisualTestContext| {
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position: blank,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position: blank,
                modifiers: Modifiers::none(),
                click_count,
            });
        }
        cx.run_until_parked();
    };
    double_click(cx);
    assert!(
        view.update(cx, |v, _| loaded(r"C:\p\child")(v)),
        "off by default: should stay"
    );
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.double_click_up = true, cx));
    });
    double_click(cx);
    wait_until(cx, &view, "back up one level", loaded(r"C:\p"));
}

#[gpui::test]
fn marquee_selects_rows(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\m", 6);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    assert!(
        bounds.size.height > row * 8.,
        "need empty space below the rows: {bounds:?}"
    );
    let x = bounds.left() + px(200.);
    // Drag up from row 7 (empty space) to the middle of row 3: selects rows 3-6 (indices 2-5).
    let start = point(x, bounds.top() + row * 6.5);
    let end = point(x + px(40.), bounds.top() + row * 2.5);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    let names = view.update(cx, |v, _| selected_names(v));
    assert_eq!(names.len(), 4, "{names:?}");
    // Click on empty space clears the selection.
    cx.simulate_click(start, Modifiers::none());
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
}

/// #1950: dragging a box with Ctrl flips what it reaches (Explorer's way): selected items inside
/// it are unselected, unselected ones selected, and ones it stops reaching go back to how they
/// were when the drag began.
#[gpui::test]
fn a_ctrl_marquee_flips_what_it_reaches(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\m", 6);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // The items in the order the rows show them.
    let all: Vec<String> = view.update(cx, |v, _| {
        v.view()
            .map_or_default(|view| view.iter().map(|e| e.name.to_string()).collect())
    });
    assert_eq!(all.len(), 6, "{all:?}");
    // The first four rows are selected before the drag.
    view.update(cx, |v, _| {
        v.selection
            .select_names(all[..4].iter().map(|n| Arc::from(n.as_str())));
    });
    let x = bounds.left() + px(200.);
    let at = |rows: f32| point(x, bounds.top() + row * rows);
    let pick = |ixs: &[usize]| -> Vec<String> { ixs.iter().map(|&i| all[i].clone()).collect() };
    // From the empty space below the rows up to the middle of the third row: the box reaches
    // rows 3 and 4 (selected, so they leave the selection) and 5 and 6 (they join it).
    cx.simulate_mouse_down(at(6.5), MouseButton::Left, Modifiers::control());
    cx.simulate_mouse_move(at(2.5), Some(MouseButton::Left), Modifiers::control());
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        pick(&[0, 1, 4, 5])
    );
    // The box shrinks to rows 5 and 6: rows 3 and 4 are selected again, 5 and 6 flipped.
    cx.simulate_mouse_move(at(4.5), Some(MouseButton::Left), Modifiers::control());
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        pick(&[0, 1, 2, 3, 4, 5])
    );
    // And to rows 4 to 6: row 4 leaves the selection, 5 and 6 join it.
    cx.simulate_mouse_move(at(3.5), Some(MouseButton::Left), Modifiers::control());
    cx.simulate_mouse_up(at(3.5), MouseButton::Left, Modifiers::control());
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        pick(&[0, 1, 2, 4, 5])
    );
}

/// Details rows end with their last column, like Explorer's: the row (and its selection wash)
/// covers the columns, and the list right of them is blank background, so a click there clears
/// the selection and a right-click opens the folder's menu.
#[gpui::test]
fn details_rows_end_with_their_columns(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\m", 6);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\m");
    wait_until(cx, &view, "load", loaded(r"C:\m"));
    cx.simulate_resize(gpui::size(px(1600.), px(800.)));
    cx.run_until_parked();
    let (bounds, row, width) = view.update(cx, |v, _| {
        (
            v.list_bounds_for_test(),
            v.row_height(),
            v.row_width_for_test().expect("Details rows have a width"),
        )
    });
    // Rows start after the list's left inset.
    let end = bounds.left() + crate::theme::list_inset() + width;
    assert!(
        end < bounds.right() - px(100.),
        "a wide window leaves blank space after the columns: {end:?} in {bounds:?}"
    );
    let y = bounds.top() + row * 1.5;
    // Inside the last column: the row.
    cx.simulate_click(point(end - px(6.), y), Modifiers::none());
    let names = view.update(cx, |v, _| selected_names(v));
    assert_eq!(names.len(), 1, "{names:?}");
    // Right of the columns, beside the same row: empty space clears the selection.
    cx.simulate_click(point(end + px(6.), y), Modifiers::none());
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
    // A right-click there opens the folder's menu, with nothing selected.
    cx.simulate_click(point(end - px(6.), y), Modifiers::none());
    let blank = point(end + px(40.), y);
    cx.simulate_mouse_down(blank, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(blank, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
    let labels = menu_labels(&view, cx).expect("a menu opens");
    assert_eq!(labels.first(), Some(&format!("{} ›", t!("menu.new"))));
    // A marquee started there selects the rows it reaches into, not the ones it doesn't.
    cx.simulate_keystrokes("escape");
    let from = point(end + px(40.), bounds.top() + row * 0.5);
    let to = point(end - px(20.), bounds.top() + row * 2.5);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 3);
    let short = point(end + px(10.), bounds.top() + row * 4.5);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(short, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(short, MouseButton::Left, Modifiers::none());
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn column_view_moves_with_arrows_and_lists_the_parent(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\m",
        vec![
            dir("one"),
            dir("two"),
            file("top.txt", 1),
            file("Zeta.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\m\one", vec![dir("inner"), file("x.txt", 1)]);
    fs.insert_many(r"C:\m\one\inner", 1);
    fs.insert_many(r"C:\m\two", 1);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\m\one");
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    // The last column is the preview, shown while the preview is on (#649).
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.preview_pane = true, cx));
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::explorer::ViewColumns);
    // The left column lists the parent, sorted like the middle column (folders first,
    // case-insensitive).
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names() == ["one", "two", "top.txt", "Zeta.txt"]
    });
    // Selecting a folder lists its contents in the right column (like Finder's next column).
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "right column lists the folder", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(crate::explorer::PreviewBody::Folder { total: 1, .. })
        )
    });
    // Right enters the folder; Left goes back up and selects it.
    cx.simulate_keystrokes("right");
    wait_until(cx, &view, "enter", loaded(r"C:\m\one\inner"));
    cx.simulate_keystrokes("left");
    wait_until(cx, &view, "back up one level", loaded(r"C:\m\one"));
    wait_until(cx, &view, "previous folder selected", |v| {
        selected_names(v) == ["inner"]
    });
}

/// Checkboxes: clicking a box toggles that item without Ctrl; clicking elsewhere on the row selects
/// only it. The header box selects all, and clicking again clears.
#[gpui::test]
fn item_checkboxes_add_to_the_selection(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    use gpui::{Modifiers, point, px};
    let fs = FakeFs::new();
    fs.insert_many(r"C:\k", 5);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.show_checkboxes = true, cx));
    });
    cx.run_until_parked();
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // The box is at the far left: the list's left inset, row padding 12 + half the box 8.
    let box_x = bounds.left() + crate::theme::list_inset() + px(20.);
    let at_row = |r: f32| point(box_x, bounds.top() + row * (r + 0.5));
    cx.simulate_click(at_row(1.), Modifiers::none());
    cx.simulate_click(at_row(3.), Modifiers::none());
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)).len(),
        2,
        "both boxes should be checked"
    );
    // Click again to deselect.
    cx.simulate_click(at_row(3.), Modifiers::none());
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 1);
    // Clicking the row name selects only that item.
    cx.simulate_click(
        point(bounds.left() + px(200.), bounds.top() + row * 4.5),
        Modifiers::none(),
    );
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 1);
    // Header box: select all, click again to clear.
    let header = point(box_x, bounds.top() - crate::theme::h_header() / 2.);
    cx.simulate_click(header, Modifiers::none());
    assert_eq!(view.update(cx, |v, _| selected_names(v)).len(), 5);
    cx.simulate_click(header, Modifiers::none());
    assert!(view.update(cx, |v, _| v.selection.is_empty()));
}

/// A marquee in grouped Icons view, scrolled far down, takes the tiles drawn under it: the one a
/// click there picks, and others of its row (#1182). It used to take a row above, more so the
/// further down.
#[gpui::test]
fn a_marquee_in_grouped_icons_takes_the_tiles_under_it(cx: &mut TestAppContext) {
    // At 125% a tile is 245 px tall: a quarter of it isn't a whole pixel.
    marquee_takes_the_tiles_under_it(cx, 2., 125, true);
}

/// The same at the display scales of Windows (#1270): the list lays its rows out at whole device
/// pixels, so the marquee has to go by the height it laid out, not one it computed.
#[gpui::test]
fn a_marquee_in_grouped_icons_takes_the_tiles_under_it_at_125_percent_display(
    cx: &mut TestAppContext,
) {
    marquee_takes_the_tiles_under_it(cx, 1.25, 100, true);
}

#[gpui::test]
fn a_marquee_in_grouped_icons_takes_the_tiles_under_it_at_150_percent_display(
    cx: &mut TestAppContext,
) {
    marquee_takes_the_tiles_under_it(cx, 1.5, 100, true);
}

#[gpui::test]
fn a_marquee_in_plain_icons_takes_the_tiles_under_it_at_125_percent_display(
    cx: &mut TestAppContext,
) {
    marquee_takes_the_tiles_under_it(cx, 1.25, 100, false);
}

#[gpui::test]
fn a_marquee_in_plain_icons_takes_the_tiles_under_it_at_150_percent_display(
    cx: &mut TestAppContext,
) {
    marquee_takes_the_tiles_under_it(cx, 1.5, 100, false);
}

/// Icons view with 144 px icons and 520 items, scrolled to the end, at a display scale of
/// `window_scale` and an interface scale of `ui_pct` percent: a box drawn from the margin left of
/// the grid to a point takes the tile there and the one before it.
fn marquee_takes_the_tiles_under_it(
    cx: &mut TestAppContext,
    window_scale: f32,
    ui_pct: u32,
    grouped: bool,
) {
    use crate::settings::SettingsStore;
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    let names: Vec<String> = (b'a'..=b'z')
        .flat_map(|c| (0..20).map(move |i| format!("{}{i:02}.txt", c as char)))
        .collect();
    fs.insert_dir(r"C:\g", names.iter().map(|n| file(n, 1)).collect());
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\g");
    cx.simulate_scale_factor_change(window_scale);
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.group_rows = grouped, cx));
    });
    crate::theme::set_scale(ui_pct);
    view.update(cx, |v, cx| {
        v.pick_icon_size(crate::explorer::IconSize::LADDER[7], cx);
    });
    cx.run_until_parked();
    // Far down: End goes to the last item.
    cx.simulate_keystrokes("end");
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let (bounds, tile, left) = view.update(cx, |v, _| {
        (v.list_bounds_for_test(), v.tile(), v.grid_left_for_test())
    });
    let mut checked = 0;
    for step in 1..16 {
        // Down the second column.
        let at = point(
            bounds.left() + left + tile.w * 1.5,
            bounds.top() + bounds.size.height * (step as f32 / 16.),
        );
        cx.simulate_click(at, Modifiers::none());
        let clicked = view.update(cx, |v, _| selected_names(v));
        if clicked.len() != 1 {
            // A header or the space after a short row.
            continue;
        }
        // From the empty margin left of the grid to that tile, at the middle of what shows of
        // its picture: a point that fell just inside the tile's top would put a box starting a
        // little higher in the row above too, rightly.
        let ix = view
            .update(cx, |v, _| v.cursor)
            .expect("the click put the cursor there");
        let id: &'static str = format!("tile-visual-{ix}").leak();
        let picture = cx.debug_bounds(id).expect("the clicked tile is drawn");
        let (top, bottom) = (
            picture.top().max(bounds.top()),
            picture.bottom().min(bounds.bottom()),
        );
        if bottom - top < px(8.) {
            continue;
        }
        let at = point(at.x, (top + bottom) / 2.);
        let from = point(bounds.left() + left / 2., at.y - px(2.));
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        let boxed = view.update(cx, |v, _| selected_names(v));
        assert!(
            boxed.contains(&clicked[0]) && boxed.len() == 2,
            "the box takes the clicked tile and the one before it: {boxed:?}, clicked {clicked:?}"
        );
        checked += 1;
    }
    assert!(checked > 3, "enough tiles were under the points: {checked}");
    crate::theme::set_scale(100);
}

/// A marquee in the views of rows takes the rows under it however far down, at every density and
/// display scale (#1449): at 125% a compact row is 26.25 px, drawn 26 px tall, and a box 100 rows
/// down took the row above the one it was on.
#[gpui::test]
fn a_marquee_takes_the_rows_under_it(cx: &mut TestAppContext) {
    use crate::explorer::ViewMode;
    use crate::settings::{Density, SettingsStore};
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    let names: Vec<String> = (0..520).map(|i| format!("f{i:03}.txt")).collect();
    fs.insert_dir(r"C:\g", names.iter().map(|n| file(n, 1)).collect());
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\g");
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    for mode in [ViewMode::Details, ViewMode::Columns] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        for density in [Density::Compact, Density::Standard, Density::Comfortable] {
            cx.update(|_, cx| {
                SettingsStore::global(cx)
                    .update(cx, |s, cx| s.update(|st| st.density = density, cx));
            });
            for scale in [1., 1.25, 1.5, 1.75, 2.25] {
                cx.simulate_scale_factor_change(scale);
                cx.simulate_keystrokes("end");
                for _ in 0..3 {
                    cx.update(|window, _| window.refresh());
                    cx.run_until_parked();
                }
                let list = view.update(cx, |v, _| v.list_bounds_for_test());
                let mut checked = 0;
                for ix in (400..520).step_by(3) {
                    let id: &'static str = format!("row-{ix}").leak();
                    let Some(row) = cx
                        .debug_bounds(id)
                        .filter(|r| r.top() > list.top() && r.bottom() < list.bottom())
                    else {
                        continue;
                    };
                    // From the empty inset left of the rows into this one only.
                    let y = row.center().y;
                    let (from, to) = (
                        point(row.left() - px(2.), y - px(2.)),
                        point(row.left() + px(60.), y + px(2.)),
                    );
                    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
                    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
                    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
                    assert_eq!(
                        view.update(cx, |v, _| selected_names(v)),
                        [names[ix].as_str()],
                        "{mode:?}, {density:?}, {scale}"
                    );
                    checked += 1;
                }
                assert!(checked > 2, "{mode:?}, {density:?}, {scale}: {checked}");
            }
        }
    }
}

/// The same down the columns of the List view, whose rows are drawn in whole device pixels too
/// (#1449).
#[gpui::test]
fn a_marquee_takes_the_cells_down_a_column(cx: &mut TestAppContext) {
    use crate::explorer::ViewMode;
    use crate::settings::{Density, SettingsStore};
    use gpui::{Modifiers, MouseButton, point, px};
    let fs = FakeFs::new();
    // A little over one column's worth, so few rows are drawn.
    let names: Vec<String> = (0..110).map(|i| format!("f{i:03}.txt")).collect();
    fs.insert_dir(r"C:\g", names.iter().map(|n| file(n, 1)).collect());
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\g");
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    cx.simulate_resize(gpui::size(px(700.), px(1900.)));
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    for density in [Density::Compact, Density::Comfortable] {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.density = density, cx));
        });
        for scale in [1.25, 1.75] {
            cx.simulate_scale_factor_change(scale);
            for _ in 0..3 {
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
            }
            let column = cx.debug_bounds("list-column-0").unwrap();
            let mut checked = 0;
            for (ix, name) in names.iter().enumerate().step_by(9) {
                let id: &'static str = format!("row-{ix}").leak();
                let Some(row) = cx
                    .debug_bounds(id)
                    .filter(|r| r.left() < column.right() && r.bottom() <= column.bottom())
                else {
                    continue;
                };
                // From the gap after the column back into this cell only.
                let y = row.center().y;
                let (from, to) = (
                    point(row.right() + px(2.), y - px(2.)),
                    point(row.right() - px(8.), y + px(2.)),
                );
                cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
                cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
                cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
                assert_eq!(
                    view.update(cx, |v, _| selected_names(v)),
                    [name.as_str()],
                    "{density:?}, {scale}"
                );
                checked += 1;
            }
            assert!(checked > 4, "{density:?}, {scale}: {checked}");
        }
    }
}

/// Grouped details: sections by sort column; headers take rows but aren't items. Clicking a header
/// selects its section, and the keyboard steps item by item, skipping headers.
#[gpui::test]
fn grouped_details_have_clickable_headers(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;
    use gpui::{Modifiers, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\g",
        vec![
            dir("docs"),
            file("apple.txt", 1),
            file("avocado.txt", 1),
            file("banana.txt", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\g");
    wait_until(cx, &view, "load", loaded(r"C:\g"));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.group_rows = true;
                    st.group_folders_own = true;
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    let rows = view.update(cx, |v, _| v.groups().map(|g| g.rows.len()));
    assert_eq!(rows, Some(7), "4 items plus 3 headers (folders, A, B)");
    let (bounds, row) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    // Row 3 is the "A" header (folder header, docs, A header).
    cx.simulate_click(
        point(bounds.left() + px(200.), bounds.top() + row * 2.5),
        Modifiers::none(),
    );
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["apple.txt", "avocado.txt"]
    );
    // Keyboard: down from avocado is banana, skipping B's header.
    cx.update(|_, cx| view.update(cx, |v, cx| v.select_index(2, cx)));
    cx.simulate_keystrokes("down");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["banana.txt"]);
}

/// #313: in a narrow window the column chips of Settings › Browsing › Details view wrap onto
/// more lines; the card's title keeps a third of the row instead of being squeezed to a letter a
/// line.
#[gpui::test]
fn column_chips_wrap_in_a_narrow_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    let (_ws, cx) = setup_workspace(cx, fs, r"C:\o");
    // Narrow, and tall enough for the Browsing page's last group.
    cx.simulate_resize(gpui::size(gpui::px(820.), gpui::px(2400.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_browsing"));
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let card = cx
        .debug_bounds("columns-card")
        .expect("the columns card is drawn");
    let chips = cx
        .debug_bounds("column-chips")
        .expect("the chips are drawn");
    assert!(
        chips.left() - card.left() >= card.size.width / 3.,
        "the title keeps its room: card {card:?}, chips {chips:?}"
    );
    assert!(chips.right() <= card.right(), "the chips stay in the card");
    assert!(
        chips.size.height > gpui::px(40.),
        "the chips wrap onto more lines: {chips:?}"
    );
}

/// In a narrow window the Details columns keep their widths, like Explorer: the list scrolls
/// sideways (the header with it) instead of dropping any. The preview pane gives way first,
/// narrowing and then hiding, and it comes back when the window grows.
#[gpui::test]
fn narrow_window_scrolls_columns_and_squeezes_the_preview(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\n", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\n");
    wait_until(cx, &view, "load", loaded(r"C:\n"));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    let at = |cx: &mut VisualTestContext, width: f32| {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(700.)));
        cx.run_until_parked();
        assert_eq!(
            super::tests_columns::header_read(cx),
            super::tests_columns::header_names(&[
                crate::prefs::Col::Name,
                crate::prefs::Col::Modified,
                crate::prefs::Col::Type,
                crate::prefs::Col::Size
            ]),
            "every column stays at {width}"
        );
        view.update(cx, |v, _| v.fit_for_test())
    };
    // (preview pane, its width): 22 % of the window, between 280 and 380 px, while the bare list
    // (a 200 px name and the size column) fits beside it.
    assert_eq!(at(cx, 1800.), (true, 380.));
    // A Name column sized wider than the pane has room for: the list scrolls, nothing drops.
    cx.update(|_, cx| crate::prefs::set_width(crate::prefs::Col::Name, Some(px(560.)), cx));
    assert_eq!(at(cx, 1000.), (true, 220.));
    let (list, row) = view.update(cx, |v, _| {
        (v.list_bounds_for_test(), v.row_width_for_test())
    });
    assert!(row > Some(list.size.width), "{row:?} in {list:?}");
    let max = view.update(cx, |v, _| v.list_scroll_max_for_test());
    assert!(
        max.x > px(0.),
        "columns wider than the pane scroll: {max:?}"
    );
    // Shift+wheel (sideways) scrolls the rows, and the header follows.
    cx.simulate_event(ScrollEvent {
        position: list.origin + point(px(80.), px(40.)),
        delta: ScrollDelta::Pixels(point(px(-60.), px(0.))),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    let scrolled = view.update(cx, |v, _| v.list_scroll_for_test().x);
    assert!(scrolled < px(0.), "{scrolled:?}");
    assert_eq!(
        view.update(cx, |v, _| v.header_offset_for_test()),
        Some(scrolled)
    );
    // The preview pane is already at its minimum, so the list is what shrinks now (#1006).
    assert_eq!(at(cx, 880.), (true, 220.), "the preview pane stays narrow");
    // It hides below 872 (bare list 404 + preview minimum 220 + sidebar 248): 800 is well past.
    assert!(!at(cx, 800.).0, "and finally hides");
    assert_eq!(at(cx, 1800.), (true, 380.), "it comes back");
    view.update(cx, |_, cx| {
        crate::prefs::set_width(crate::prefs::Col::Name, None, cx);
        cx.notify();
    });
    cx.run_until_parked();
    // Wide enough again: no sideways scroll left, header back in line.
    assert_eq!(view.update(cx, |v, _| v.list_scroll_for_test().x), px(0.));
    assert_eq!(
        view.update(cx, |v, _| v.header_offset_for_test()),
        Some(px(0.))
    );
}

/// #7: the name to select may come from a path in another case than the folder's entry (a typed
/// path, or one another program passed); it is still selected, under the entry's spelling.
#[gpui::test]
fn a_name_in_another_case_is_still_selected_after_navigating(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("Child"), dir("other")]);
    fs.insert_many(r"C:\p\Child", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p\Child");
    wait_until(cx, &view, "load", loaded(r"C:\p\Child"));
    view.update(cx, |e, cx| {
        e.navigate_selecting(
            PathBuf::from(r"C:\p"),
            NavKind::New,
            Some("child".into()),
            cx,
        );
    });
    wait_until(cx, &view, "up", loaded(r"C:\p"));
    cx.run_until_parked();
    assert_eq!(view.update(cx, |e, _| selected_names(e)), vec!["Child"]);
    assert!(
        view.update(cx, |e, _| e.cursor).is_some(),
        "and gets the cursor"
    );
}

/// #7: going back to an ancestor more than one level up selects the folder on the way, as
/// File Explorer does, not only when it is the direct parent.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn going_back_to_an_ancestor_selects_the_folder_on_the_way(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("b"), dir("x")]);
    fs.insert_dir(r"C:\a\b", vec![dir("c")]);
    fs.insert_many(r"C:\a\b\c", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a");
    wait_until(cx, &view, "a", loaded(r"C:\a"));
    view.update(cx, |e, cx| {
        e.navigate(PathBuf::from(r"C:\a\b\c"), NavKind::New, cx);
    });
    wait_until(cx, &view, "c", loaded(r"C:\a\b\c"));
    view.update_in(cx, |e, window, cx| {
        e.go_back(&crate::explorer::GoBack, window, cx);
    });
    wait_until(cx, &view, "back", loaded(r"C:\a"));
    cx.run_until_parked();
    assert_eq!(view.update(cx, |e, _| selected_names(e)), vec!["b"]);
}

/// A folder named by its desktop.ini sorts and jumps by that name, as in File Explorer, and F2
/// edits that name (#370).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_localized_folder_sorts_jumps_and_renames_by_its_shown_name(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\u",
        vec![
            Entry::new("Alpha", EntryKind::Dir, 0, None, 0),
            Entry::new("Beta", EntryKind::Dir, 0, None, 0),
            Entry::new("Documents", EntryKind::Dir, 0, None, 0x1),
        ],
    );
    let text = "[.ShellClassInfo]\r\nLocalizedResourceName=Aardvark\r\n";
    let mut ini = vec![0xFF, 0xFE];
    ini.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    fs.set_content(r"C:\u\Documents\desktop.ini", ini);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\u");
    wait_until(cx, &view, "sorted by the shown name", |v| {
        loaded(r"C:\u")(v) && names(v) == ["Documents", "Alpha", "Beta"]
    });

    // Typing jumps by the shown name.
    cx.simulate_input("aar");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("Documents")
    );

    cx.simulate_keystrokes("f2");
    cx.run_until_parked();
    let edited = view.update(cx, |v, cx| {
        v.renaming
            .as_ref()
            .map(|r| (r.name.to_string(), r.input.read(cx).text().to_owned()))
    });
    assert_eq!(
        edited,
        Some(("Documents".to_owned(), "Aardvark".to_owned())),
        "the shown name is edited"
    );
}

/// A folder on another disk with a `desktop.ini` that names it (the Downloads folder, renamed in
/// File Explorer): its parent's listing, `attributes` on the folder, and the file.
fn disk_with_renamed_folder(attributes: u32, value: &str) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"E:\Disk",
        vec![Entry::new("Downloads", EntryKind::Dir, 0, None, attributes)],
    );
    fs.insert_dir(r"E:\Disk\Downloads", vec![file("a.txt", 1)]);
    let text = format!(
        "[.ShellClassInfo]\r\nLocalizedResourceName={value}\r\nIconResource=SHELL32.dll,4\r\n"
    );
    let mut ini = vec![0xFF, 0xFE];
    ini.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    fs.set_content(r"E:\Disk\Downloads\desktop.ini", ini);
    fs
}

/// What the tab and the path bar call the folder `view` shows, and the path it is on.
fn tab_and_path_bar_name(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> (String, String) {
    view.update(cx, |v, _| {
        let path = v.current_path().map_or_default(Path::to_path_buf);
        (v.folder_title().to_string(), v.path_label(&path))
    })
}

/// #2125: a folder a `desktop.ini` names, entered from its parent's list, is called by that name
/// in the tab and the path bar, as in the list it was chosen in; it still opens on its own path.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_entered_folder_keeps_the_name_its_desktop_ini_gives_it(cx: &mut TestAppContext) {
    for attributes in [0x1, 0x4, 0x1 | 0x10] {
        let fs = disk_with_renamed_folder(attributes, "Zu Sortieren");
        let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"E:\Disk");
        wait_until(cx, &view, "the disk", loaded(r"E:\Disk"));
        view.update(cx, |e, cx| {
            e.navigate(PathBuf::from(r"E:\Disk\Downloads"), NavKind::New, cx);
        });
        wait_until(cx, &view, "entered", |v| {
            loaded(r"E:\Disk\Downloads")(v) && v.folder_title() == "Zu Sortieren"
        });
        let (tab, bar) = tab_and_path_bar_name(&view, cx);
        assert_eq!(
            (tab.as_str(), bar.as_str()),
            ("Zu Sortieren", "Zu Sortieren")
        );
        assert_eq!(
            view.update(cx, |v, _| v.current_path().map(Path::to_path_buf)),
            Some(PathBuf::from(r"E:\Disk\Downloads")),
            "the path is the folder's own"
        );
    }
}

/// #2125: a folder that is neither read-only nor system isn't read for a name, as in File
/// Explorer, wherever it is entered from: the list, the tab and the path bar all say its own.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_unmarked_folder_keeps_its_own_name(cx: &mut TestAppContext) {
    let fs = disk_with_renamed_folder(0x10, "Zu Sortieren");
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"E:\Disk");
    wait_until(cx, &view, "the disk", loaded(r"E:\Disk"));
    for _ in 0..4 {
        cx.run_until_parked();
    }
    let listed = view.update(cx, |v, _| {
        let entries = v.model.as_ref().map(|m| Arc::clone(&m.entries));
        entries.map_or_default(|e| {
            e.iter()
                .map(|e| v.shown_name_of(e).to_string())
                .collect::<Vec<_>>()
        })
    });
    assert_eq!(
        listed,
        ["Downloads"],
        "the list shows the folder's own name"
    );
    view.update(cx, |e, cx| {
        e.navigate(PathBuf::from(r"E:\Disk\Downloads"), NavKind::New, cx);
    });
    wait_until(cx, &view, "entered", loaded(r"E:\Disk\Downloads"));
    for _ in 0..4 {
        cx.run_until_parked();
    }
    let (tab, bar) = tab_and_path_bar_name(&view, cx);
    assert_eq!((tab.as_str(), bar.as_str()), ("Downloads", "Downloads"));
}

/// #2125: a folder opened without its parent ever being listed (typed in, or restored with the
/// tabs) is named by its own `desktop.ini`, read once it is open; the same condition holds.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_opened_directly_is_named_by_its_own_desktop_ini(cx: &mut TestAppContext) {
    let fs = disk_with_renamed_folder(0x1, "Zu Sortieren");
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"E:\Disk\Downloads");
    wait_until(cx, &view, "named", |v| {
        loaded(r"E:\Disk\Downloads")(v) && v.folder_title() == "Zu Sortieren"
    });
    let (tab, bar) = tab_and_path_bar_name(&view, cx);
    assert_eq!(
        (tab.as_str(), bar.as_str()),
        ("Zu Sortieren", "Zu Sortieren")
    );
}

/// [`a_folder_opened_directly_is_named_by_its_own_desktop_ini`] for a folder that isn't marked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_opened_directly_without_the_mark_keeps_its_own_name(cx: &mut TestAppContext) {
    let fs = disk_with_renamed_folder(0x10, "Zu Sortieren");
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"E:\Disk\Downloads");
    wait_until(cx, &view, "load", loaded(r"E:\Disk\Downloads"));
    for _ in 0..4 {
        cx.run_until_parked();
    }
    let (tab, bar) = tab_and_path_bar_name(&view, cx);
    assert_eq!(
        (tab.as_str(), bar.as_str()),
        ("Downloads", "Downloads"),
        "not marked"
    );
}

/// #2125: a name written as a resource string (`@shell32.dll,-21798`) is the string Windows
/// finds there, in the tab as in the list; a plain one is used as it is.
#[cfg(windows)]
#[gpui::test]
fn a_resource_string_name_reads_the_same_in_the_tab_and_the_list(cx: &mut TestAppContext) {
    let value = r"@%SystemRoot%\system32\shell32.dll,-21798";
    let wanted = crate::platform::sys::resolve_indirect_string(value);
    assert!(!wanted.starts_with('@'), "the string resolves: {wanted:?}");
    let fs = disk_with_renamed_folder(0x1, value);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"E:\Disk\Downloads");
    wait_until(cx, &view, "load", loaded(r"E:\Disk\Downloads"));
    wait_until(cx, &view, "named", |v| v.folder_title() == wanted.as_str());
    let (tab, bar) = tab_and_path_bar_name(&view, cx);
    assert_eq!((tab, bar), (wanted.clone(), wanted));
}

/// #1345: a name cut right after its leading dash was shown as a lone "…": the cut removes the
/// punctuation before the ellipsis (so `foo-bar` doesn't become `foo-…`), and that took all of
/// `-`. The dash stays when it is all that is left of the name.
#[gpui::test]
fn a_name_cut_after_its_dash_keeps_the_dash(cx: &mut TestAppContext) {
    let font = crate::theme::ui_font_at(gpui::FontWeight::NORMAL);
    let size = crate::theme::fs_14();
    let (system, id) = cx.update(|cx| {
        let system = Arc::clone(cx.text_system());
        let id = system.resolve_font(&font);
        (system, id)
    });
    let width = |c: char| system.layout_width(id, size, c);
    assert!(width('A') > gpui::px(1.), "the test font has glyphs");
    // Room for "-" and "…" and a quarter of the next letter: "-A…" doesn't fit.
    let room = width('-') + width('…') + width('A') * 0.25;
    let runs = [gpui::TextRun {
        len: "-Attack".len(),
        font: font.clone(),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let mut wrapper = system.line_wrapper(font, size);
    let (shown, _) =
        wrapper.truncate_line("-Attack".into(), room, "…", &runs, gpui::TruncateFrom::End);
    assert_eq!(&*shown, "-…");
}

/// The status row's "hidden" hint names the key "Show hidden items" has now, not the one it had
/// by default, and says nothing of a key when the user cleared it (#1778).
#[gpui::test]
fn the_hidden_hint_names_the_key_it_has_now(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\h",
        vec![
            file("a.txt", 1),
            Entry::new("h.txt", EntryKind::File, 1, None, 0x2),
        ],
    );
    let (ws, cx) = setup_workspace(cx, fs, r"C:\h");
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(800.)));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\h"));
    // Drawn, so the pane has its width and the bar isn't the compact one.
    for _ in 0..2 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    let status = |cx: &mut VisualTestContext| view.update(cx, |v, cx| v.info_parts(cx)).join(" | ");
    let rebind = |cx: &mut VisualTestContext, keys: &[&str]| {
        let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| {
                        st.shortcuts.insert("toggle_hidden".to_owned(), keys);
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
    };

    let by_default = status(cx);
    assert!(by_default.contains("1 hidden (Ctrl+H"), "{by_default}");

    rebind(cx, &["ctrl-alt-h"]);
    let moved = status(cx);
    assert!(
        moved.contains("Ctrl+Alt+H") && !moved.contains("Ctrl+H"),
        "the key it has now: {moved}"
    );

    rebind(cx, &[]);
    let cleared = status(cx);
    assert!(
        cleared.contains("1 hidden") && !cleared.contains('('),
        "no key, no hint: {cleared}"
    );
}
