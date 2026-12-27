// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for "Similar results" in search results (#396, `explorer/similar.rs`): names that
//! only have the letters in order wait behind one closed row, or show under a note when nothing
//! matches as typed.

use super::*;
use crate::explorer::scope::Scope;
use crate::explorer::similar::SimilarRow;
use crate::global_search::{GlobalSearch, Roots};

/// Opens "This PC" search on a fake C: with `files` in `C:\tools`, and types `query`.
fn whole_pc<'a>(
    cx: &'a mut TestAppContext,
    files: Vec<Entry>,
    query: &str,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![]);
    fs.insert_dir(r"C:\tools", files);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.update(|_, cx| {
        GlobalSearch::init(
            fs as Arc<dyn arke_core::Fs>,
            shell as Arc<dyn Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        );
        GlobalSearch::enable(cx);
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input(query);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_scope(Scope::Computer, cx);
            v.keep_filter_focus(window, cx);
            v.run_global(cx);
        });
    });
    (view, cx)
}

/// The count at the start of the status bar.
fn shown_count(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> String {
    view.update(cx, |v, cx| v.info_parts(cx))
        .first()
        .cloned()
        .unwrap_or_default()
}

/// The reporter's case: one file with that name, plenty sharing a few letters. Only the real
/// hit is listed and counted, with a closed row under it; opening it lists the similar names
/// after the exact one (in any sort order), closing it takes them away again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn whole_pc_lists_names_as_typed_and_similar_ones_on_request(cx: &mut TestAppContext) {
    let exact = r"C:\tools\validrive.exe";
    let (view, cx) = whole_pc(
        cx,
        vec![
            file("validrive.exe", 1),
            file("vacation_list_drive.txt", 1),
            file("valid_drive_notes.md", 1),
            file("other.txt", 1),
        ],
        "validrive",
    );
    wait_until(cx, &view, "the exact hit", |v| final_hits(v) == [exact]);
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
        assert_eq!(v.search_row_count(), 2, "the hit and the closed row");
    });
    assert_eq!(shown_count(&view, cx), tn!("info.matched", 1));

    // Open: the similar names come after the exact one, and count.
    view.update(cx, Explorer::toggle_similar);
    wait_until(cx, &view, "similar results", |v| final_hits(v).len() == 3);
    let hits = view.update(cx, |v, _| final_hits(v));
    assert_eq!(hits[0], exact);
    let mut similar = hits[1..].to_vec();
    similar.sort();
    assert_eq!(
        similar,
        [
            r"C:\tools\vacation_list_drive.txt",
            r"C:\tools\valid_drive_notes.md"
        ]
    );
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Open)));
        assert_eq!(v.search.results.as_ref().map(|r| r.similar), Some(2));
        assert_eq!(v.search_row_count(), 4);
    });
    assert_eq!(shown_count(&view, cx), tn!("info.matched", 3));

    // Sorted by name either way, the exact hit stays above the similar ones.
    for _ in 0..2 {
        view.update(cx, |v, cx| {
            v.click_search_header(arke_core::SearchColumn::Name, cx);
        });
        let hits = view.update(cx, |v, _| final_hits(v));
        assert_eq!(hits[0], exact, "{hits:?}");
        assert_eq!(hits.len(), 3);
    }
    view.update(cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Name, cx);
    });

    // The cursor on a similar hit moves up to the last exact one when they close.
    view.update(cx, |v, cx| {
        v.select_index(2, cx);
        v.toggle_similar(cx);
    });
    view.update(cx, |v, _| {
        assert_eq!(final_hits(v), [exact]);
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
        assert_eq!(v.search.cursor, Some(0));
    });
    assert_eq!(shown_count(&view, cx), tn!("info.matched", 1));
    // Closed stays closed when the results come in again (the index changed).
    view.update(cx, Explorer::run_global);
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();
    view.update(cx, |v, _| assert_eq!(final_hits(v), [exact]));
}

/// Nothing matches as typed: the similar names show right away, under a note instead of the
/// row. A query starting with `'` asks for exact matches only: no row, and no similar names.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn whole_pc_shows_similar_names_when_none_match_as_typed(cx: &mut TestAppContext) {
    let (view, cx) = whole_pc(
        cx,
        vec![file("vacation_list_drive.txt", 1), file("other.txt", 1)],
        "validrive",
    );
    wait_until(cx, &view, "similar results", |v| {
        final_hits(v) == [r"C:\tools\vacation_list_drive.txt"]
    });
    view.update(cx, |v, cx| {
        assert_eq!(v.similar_row(), Some((0, SimilarRow::Only)));
        assert_eq!(v.search_row_count(), 2, "the note and the hit");
        // The note can't be closed.
        v.toggle_similar(cx);
        assert_eq!(v.similar_row(), Some((0, SimilarRow::Only)));
    });
    assert_eq!(shown_count(&view, cx), tn!("info.matched", 1));

    // Exact only.
    cx.simulate_keystrokes("home");
    cx.simulate_input("'");
    view.update(cx, |v, _| assert_eq!(v.query, "'validrive"));
    wait_until(cx, &view, "no similar names", |v| {
        v.search
            .results
            .as_ref()
            .is_some_and(|r| r.hits.is_empty() && !r.searching)
    });
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), None);
        assert_eq!(v.search_row_count(), 0);
    });
}

/// Subfolders work the same way: the walk matches names as typed, similar names once the row is
/// opened (the folders aren't walked again), and right away under the note when nothing matches
/// as typed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn subfolder_search_lists_similar_names_after_exact_ones(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("sub"), file("notes.txt", 1)]);
    fs.insert_dir(
        r"C:\s\sub",
        vec![file("n_o_t_e_s.md", 1), file("vacation_list_drive.txt", 1)],
    );
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\s");
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("notes");
    wait_until(cx, &view, "the exact hit", |v| {
        final_hits(v) == ["notes.txt"]
    });
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
    });
    let listed = fs.read_dir_calls();
    view.update(cx, Explorer::toggle_similar);
    wait_until(cx, &view, "similar results", |v| {
        final_hits(v) == ["notes.txt", r"sub\n_o_t_e_s.md"]
    });
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Open)));
        assert_eq!(v.search.results.as_ref().map(|r| r.similar), Some(1));
    });
    assert_eq!(fs.read_dir_calls(), listed, "opening didn't walk again");

    // Typing on closes them: the new text matches as typed again.
    cx.simulate_input(".");
    wait_until(cx, &view, "exact again", |v| final_hits(v) == ["notes.txt"]);
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
    });

    // Nothing as typed: similar names right away, under the note.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("validrive");
    view.update(cx, |v, _| assert_eq!(v.query, "validrive"));
    wait_until(cx, &view, "similar results", |v| {
        final_hits(v) == [r"sub\vacation_list_drive.txt"]
    });
    view.update(cx, |v, _| {
        assert_eq!(v.similar_row(), Some((0, SimilarRow::Only)));
    });
}

/// A key pressed and let go (some actions wait for the release, see `tests/a11y_tree.rs`).
fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// "Similar results" is a stop for the cursor keys like a row: Down from the last exact hit
/// lands on it (and stays there while it is closed), Enter and Space open and close it with the
/// cursor kept on it, so Down goes on to the first similar hit and Up comes back. On it, no hit
/// is under the cursor: Enter opens nothing and the count stays that of the hits.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_similar_results_row_is_a_keyboard_stop(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\k",
        vec![dir("sub"), file("notes.txt", 1), file("notes-old.txt", 1)],
    );
    fs.insert_dir(r"C:\k\sub", vec![file("n_o_t_e_s.md", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("notes");
    wait_until(cx, &view, "the exact hits", |v| {
        final_hits(v).len() == 2 && v.similar_row() == Some((2, SimilarRow::Closed))
    });
    let at = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        view.update(cx, |v, _| (v.search.cursor, v.similar_focused()))
    };

    // From the box into the list, onto the first hit; then the second, then the row.
    press(cx, "down");
    assert_eq!(at(&view, cx), (Some(0), false));
    press(cx, "down");
    assert_eq!(at(&view, cx), (Some(1), false));
    press(cx, "down");
    assert_eq!(at(&view, cx), (None, true), "on the row");
    press(cx, "down");
    assert_eq!(at(&view, cx), (None, true), "closed, it is the last stop");
    press(cx, "end");
    assert_eq!(at(&view, cx), (None, true));
    assert_eq!(shown_count(&view, cx), tn!("info.matched", 2));

    // Enter opens it; the cursor stays, Down goes to the first similar hit, Up comes back.
    press(cx, "enter");
    wait_until(cx, &view, "similar results", |v| {
        final_hits(v).len() == 3 && v.similar_row() == Some((2, SimilarRow::Open))
    });
    assert_eq!(at(&view, cx), (None, true), "the cursor stays on the row");
    assert!(
        shell.opened.lock().is_empty(),
        "Enter on the row opens nothing"
    );
    press(cx, "down");
    assert_eq!(at(&view, cx), (Some(2), false), "the first similar hit");
    assert_eq!(
        view.update(cx, |v, _| final_hits(v)[2].clone()),
        r"sub\n_o_t_e_s.md"
    );
    press(cx, "up");
    assert_eq!(at(&view, cx), (None, true));
    press(cx, "up");
    assert_eq!(at(&view, cx), (Some(1), false), "the last exact hit");

    // Space closes it, from the row.
    press(cx, "down");
    press(cx, "space");
    wait_until(cx, &view, "closed again", |v| {
        final_hits(v).len() == 2 && v.similar_row() == Some((2, SimilarRow::Closed))
    });
    assert_eq!(at(&view, cx), (None, true));
    assert_eq!(shown_count(&view, cx), tn!("info.matched", 2));
    // Up leaves it for the hits; Home goes to the first.
    press(cx, "up");
    assert_eq!(at(&view, cx), (Some(1), false));
    press(cx, "home");
    assert_eq!(at(&view, cx), (Some(0), false));
}

/// Opens a folder of `files` and types `query` in its search box, on "This folder".
fn this_folder<'a>(
    cx: &'a mut TestAppContext,
    files: Vec<Entry>,
    query: &str,
) -> (Entity<Explorer>, Arc<FakeShell>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\h", files);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\h");
    wait_until(cx, &view, "load", loaded(r"C:\h"));
    cx.dispatch_action(FocusFilter);
    cx.simulate_input(query);
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    (view, shell, cx)
}

/// The status bar's count while the folder is filtered.
fn filtered(shown: usize, total: usize) -> String {
    t!(
        "info.filtered",
        shown = arke_core::format::format_count(shown),
        total = arke_core::format::format_count(total)
    )
    .into_owned()
}

/// #1364, #1096: "This folder" lists the names that have the text as typed. Those that only have
/// its letters in order wait behind the same closed row as in the other scopes, come after the
/// others in any sort order, and aren't counted while they are closed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn this_folder_lists_names_as_typed_and_similar_ones_on_request(cx: &mut TestAppContext) {
    let (view, _, cx) = this_folder(
        cx,
        vec![
            file("4-8-0.txt", 1),
            file("film 480p.mkv", 1),
            file("film 4x80.mkv", 1),
            file("zebra.txt", 1),
        ],
        "480",
    );
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["film 480p.mkv"], "as typed only");
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
    });
    assert_eq!(shown_count(&view, cx), filtered(1, 4));

    view.update(cx, Explorer::toggle_similar);
    view.update(cx, |v, _| {
        assert_eq!(
            view_names(v),
            ["film 480p.mkv", "4-8-0.txt", "film 4x80.mkv"]
        );
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Open)));
    });
    assert_eq!(shown_count(&view, cx), filtered(3, 4));

    // The other way round, the name as typed stays first.
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Name, false, false), cx);
    });
    wait_until(cx, &view, "sorted", |v| {
        view_names(v) == ["film 480p.mkv", "film 4x80.mkv", "4-8-0.txt"]
    });

    view.update(cx, Explorer::toggle_similar);
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["film 480p.mkv"]);
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
    });
    assert_eq!(shown_count(&view, cx), filtered(1, 4));

    // Opened for one text, they are closed for the next.
    view.update(cx, Explorer::toggle_similar);
    cx.simulate_input("p");
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["film 480p.mkv"]);
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
    });
}

/// Nothing in the folder has the text as typed: the similar names show right away, under the
/// note. `'` asks for exact names only, and conditions and wildcards have no similar ones.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn this_folder_shows_similar_names_when_none_match_as_typed(cx: &mut TestAppContext) {
    let (view, _, cx) = this_folder(
        cx,
        vec![dir("rapport"), file("report.txt", 1), file("src.txt", 1)],
        "rprt",
    );
    let shown =
        |cx: &mut VisualTestContext| view.update(cx, |v, _| (view_names(v), v.similar_row()));
    assert_eq!(
        shown(cx),
        (
            vec!["rapport".to_owned(), "report.txt".to_owned()],
            Some((0, SimilarRow::Only))
        )
    );
    cx.simulate_keystrokes("home");
    cx.simulate_input("'");
    assert_eq!(shown(cx), (Vec::new(), None), "exact only");
    for (query, names) in [
        ("*.txt ", vec!["report.txt", "src.txt"]),
        ("re*t", vec!["report.txt"]),
        ("type:folder ", vec!["rapport"]),
        ("ep", vec!["report.txt"]),
    ] {
        cx.simulate_keystrokes("escape");
        cx.dispatch_action(FocusFilter);
        cx.simulate_input(query);
        let names: Vec<String> = names.into_iter().map(ToOwned::to_owned).collect();
        assert_eq!(shown(cx), (names, None), "{query}");
    }
}

/// A search in the files' contents goes by the name typed with it the same way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn this_folder_reads_the_files_whose_name_matches_as_typed(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names = [
        "e-m-p-t-y.txt",
        "n-o-t-e-s.txt",
        "notes empty.txt",
        "notes.txt",
    ];
    fs.insert_dir(
        r"C:\r",
        names.iter().map(|n| file(n, 1)).collect::<Vec<_>>(),
    );
    for name in names {
        let text: &[u8] = if name == "notes empty.txt" {
            b"nothing"
        } else {
            b"the invoice"
        };
        fs.set_content(format!(r"C:\r\{name}"), text.to_vec());
    }
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("notes content:invoice");
    wait_until_ticking(cx, &view, "read", |v| !v.content_searching());
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["notes.txt"]);
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Closed)));
    });
    view.update(cx, Explorer::toggle_similar);
    wait_until_ticking(cx, &view, "read", |v| !v.content_searching());
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["notes.txt", "n-o-t-e-s.txt"]);
        assert_eq!(v.similar_row(), Some((1, SimilarRow::Open)));
    });

    // The only name as typed doesn't have the words in it: the similar one is read too.
    cx.simulate_keystrokes("escape");
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("empty content:invoice");
    wait_until_ticking(cx, &view, "read", |v| !v.content_searching());
    view.update(cx, |v, _| {
        assert_eq!(view_names(v), ["e-m-p-t-y.txt"]);
        assert_eq!(v.similar_row(), Some((0, SimilarRow::Only)));
    });
}

/// The row is drawn in every view: between the names as typed and the similar ones where the view
/// has rows, under the list where it has none (the List view's columns, the photo wall).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_view_of_this_folder_draws_the_similar_row(cx: &mut TestAppContext) {
    use crate::explorer::ViewMode;
    let (view, _, cx) = this_folder(
        cx,
        vec![file("n-o-t-e-s.txt", 1), file("notes.txt", 1)],
        "notes",
    );
    let draw = |cx: &mut VisualTestContext| {
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    for grouped in [false, true] {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx)
                .update(cx, |s, cx| s.update(|st| st.group_rows = grouped, cx));
        });
        for mode in [
            ViewMode::Details,
            ViewMode::Columns,
            ViewMode::Icons,
            ViewMode::List,
            ViewMode::Photos,
        ] {
            let what = format!("{mode:?}, grouped: {grouped}");
            view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
            draw(cx);
            let row = cx
                .debug_bounds("similar-row")
                .unwrap_or_else(|| panic!("{what}: the row"));
            let rows = !matches!(mode, ViewMode::List | ViewMode::Photos);
            if rows {
                let exact = cx.debug_bounds("name:notes.txt").expect("the exact name");
                assert!(row.top() >= exact.bottom(), "{what}: under the exact name");
            }
            assert!(cx.debug_bounds("name:n-o-t-e-s.txt").is_none(), "{what}");

            click_drawn(cx, "similar-row");
            draw(cx);
            view.update(cx, |v, _| {
                assert_eq!(view_names(v), ["notes.txt", "n-o-t-e-s.txt"], "{what}");
            });
            if rows {
                let row = cx.debug_bounds("similar-row").expect("the open row");
                let similar = cx
                    .debug_bounds("name:n-o-t-e-s.txt")
                    .unwrap_or_else(|| panic!("{what}: the similar name"));
                assert!(similar.top() >= row.bottom(), "{what}: under the row");
            }
            click_drawn(cx, "similar-row");
            view.update(cx, |v, _| {
                assert_eq!(view_names(v), ["notes.txt"], "{what}");
            });
        }
    }
}

/// The keyboard stops on the row in "This folder" as it does in the other scopes, in Details and,
/// with Left and Right, in the icons.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_similar_results_row_is_a_keyboard_stop_in_this_folder(cx: &mut TestAppContext) {
    use crate::explorer::ViewMode;
    let (view, shell, cx) = this_folder(
        cx,
        vec![
            file("n_o_t_e_s.md", 1),
            file("notes-old.txt", 1),
            file("notes.txt", 1),
        ],
        "notes",
    );
    let at = |cx: &mut VisualTestContext| view.update(cx, |v, _| (v.cursor, v.similar_focused()));
    for (mode, on, back) in [
        (ViewMode::Details, "down", "up"),
        (ViewMode::Icons, "right", "left"),
    ] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.run_until_parked();
        cx.dispatch_action(FocusFilter);
        // From the box into the list, onto the first item; then the second, then the row.
        press(cx, "down");
        press(cx, "home");
        assert_eq!(at(cx), (Some(0), false), "{mode:?}");
        press(cx, on);
        assert_eq!(at(cx), (Some(1), false), "{mode:?}");
        press(cx, on);
        assert_eq!(at(cx), (None, true), "{mode:?}: on the row");
        view.update(cx, |v, _| {
            assert!(
                v.selection.is_empty(),
                "{mode:?}: nothing is selected on it"
            );
        });
        press(cx, on);
        assert_eq!(at(cx), (None, true), "{mode:?}: the last stop");

        // Enter opens it and opens no file; the cursor stays.
        press(cx, "enter");
        view.update(cx, |v, _| assert_eq!(view_names(v).len(), 3, "{mode:?}"));
        assert_eq!(at(cx), (None, true), "{mode:?}");
        assert!(shell.opened.lock().is_empty());
        press(cx, on);
        assert_eq!(at(cx), (Some(2), false), "{mode:?}: the similar name");
        press(cx, back);
        assert_eq!(at(cx), (None, true), "{mode:?}");
        press(cx, back);
        assert_eq!(at(cx), (Some(1), false), "{mode:?}");
        // With Shift the selection goes over the row.
        let extend = format!("shift-{on}");
        cx.simulate_keystrokes(&extend);
        cx.simulate_keystrokes(&extend);
        view.update(cx, |v, _| {
            assert_eq!(selected_names(v).len(), 2, "{mode:?}");
        });
        press(cx, back);

        // Space closes it.
        press(cx, "space");
        view.update(cx, |v, _| assert_eq!(view_names(v).len(), 2, "{mode:?}"));
        assert_eq!(at(cx), (None, true), "{mode:?}");
    }
}
