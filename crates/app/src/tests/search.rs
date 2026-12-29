// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: searching: the live filter, subfolders, content and the whole computer.

use super::*;

/// Stands for a folder's name in a message, to find the text around it.
const HOLE: &str = "\u{1}";

/// Whether `name` is one the pane's search box goes by. A screen reader names the box by its
/// placeholder, which says where it searches: this folder, its subfolders, this PC.
fn is_search_box_name(name: &str) -> bool {
    let plain = [
        format!("{}{FIND_KEY}", t!("filter.placeholder")),
        t!("filter.search_placeholder").into_owned(),
        t!("filter.computer_placeholder").into_owned(),
    ];
    if plain.iter().any(|message| message == name) {
        return true;
    }
    [
        (t!("filter.placeholder_in", folder = HOLE), FIND_KEY),
        (t!("filter.search_in_placeholder", name = HOLE), ""),
    ]
    .iter()
    .filter_map(|(message, key)| {
        message
            .split_once(HOLE)
            .map(|(b, a)| (b, format!("{a}{key}")))
    })
    .any(|(before, after)| {
        name.len() > before.len() + after.len()
            && name.starts_with(before)
            && name.ends_with(&after)
    })
}

/// What the placeholders of a folder's box end with: the key "Find in this folder" has by default.
const FIND_KEY: &str = " (Ctrl+F)";

/// Whether `node` is the pane's search box: a text box named like it, and not the Recycle Bin's
/// own box, whose name "Search Recycle Bin (Ctrl+F)" reads like "Search %{folder} (Ctrl+F)".
fn is_search_box(node: &screen::Node<'_>) -> bool {
    node.role() == "TextInput"
        && is_search_box_name(node.label())
        && node.label() != format!("{}{FIND_KEY}", t!("recycle.search_placeholder"))
}

/// Whether the keyboard is in the pane's search box, as a screen reader finds it.
pub(super) fn in_search_box(cx: &mut VisualTestContext) -> bool {
    screen::connect(cx);
    screen::Screen::read(cx)
        .focused()
        .is_some_and(|n| is_search_box(&n))
}

/// The name a screen reader reads for the pane's search box: its placeholder.
pub(super) fn search_box_name(cx: &mut VisualTestContext) -> String {
    screen::connect(cx);
    let names: Vec<String> = screen::Screen::read(cx)
        .with_role("TextInput")
        .filter(is_search_box)
        .map(|n| n.label().to_owned())
        .collect();
    assert_eq!(names.len(), 1, "one search box: {names:?}");
    names[0].clone()
}

/// The condition tokens in the search box, as a screen reader finds them: by their × buttons,
/// each named after its token.
pub(super) fn search_tokens(cx: &mut VisualTestContext) -> Vec<String> {
    let message = t!("filter.remove_named", name = HOLE);
    let (before, after) = message
        .split_once(HOLE)
        .expect("the message names the token");
    screen::connect(cx);
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| {
            n.role() == "Button"
                && n.json()["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("filter-token-remove"))
        })
        .filter_map(|n| {
            let name = n.label().strip_prefix(before)?.strip_suffix(after)?;
            Some(name.to_owned())
        })
        .collect()
}

/// Whether the keyboard is in the search panel, the control it is on there, and the open filter's
/// menu with the row it is on.
pub(super) type PanelRead = (bool, Option<String>, Option<(String, Option<usize>)>);

/// The search panel as a screen reader finds it: whether the keyboard is in it, the name of the
/// control the keyboard is on there, and the open filter's menu with the row the keyboard is on
/// (counted from 0). All empty while the panel isn't shown.
pub(super) fn panel_read(cx: &mut VisualTestContext) -> PanelRead {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let name = t!("search.panel");
    let Some(panel) = screen.with_role("Group").find(|n| n.label() == name) else {
        return (false, None, None);
    };
    let inside = panel.descendants();
    let focused = screen
        .focused()
        .filter(|f| f.id() == panel.id() || inside.iter().any(|n| n.id() == f.id()));
    let on = focused
        .filter(|f| f.role() != "ListBoxOption")
        .map(|f| f.label().to_owned());
    let menu = inside.iter().find(|n| n.role() == "ListBox").map(|list| {
        let rows: Vec<_> = list
            .descendants()
            .into_iter()
            .filter(|n| n.role() == "ListBoxOption")
            .collect();
        let at = focused.and_then(|f| rows.iter().position(|row| row.id() == f.id()));
        (list.label().to_owned(), at)
    });
    (focused.is_some(), on, menu)
}

/// Whether the search panel is shown.
pub(super) fn panel_shown(cx: &mut VisualTestContext) -> bool {
    screen::connect(cx);
    let name = t!("search.panel");
    screen::Screen::read(cx)
        .with_role("Group")
        .any(|n| n.label() == name)
}

/// The name a screen reader reads for `item` of the search panel.
pub(super) fn panel_name(item: crate::explorer::scope::PanelItem) -> String {
    use crate::explorer::scope::PanelItem;
    match item {
        PanelItem::Scope(scope) => scope.label().into_owned(),
        PanelItem::Filter(facet) => filter_name(facet),
        PanelItem::ClearFilters => t!("filter.clear_all").into_owned(),
        PanelItem::Contents => t!("filter.contents_tip").into_owned(),
        PanelItem::IndexService | PanelItem::IndexRebuild => {
            panic!("the index buttons aren't named here")
        }
    }
}

/// The name of `facet`'s filter: its dropdown's, and its menu's.
pub(super) fn filter_name(facet: arke_core::index_query::Facet) -> String {
    use arke_core::index_query::Facet;
    match facet {
        Facet::Type => t!("filter.type"),
        Facet::Size => t!("filter.size"),
        Facet::Date => t!("filter.date"),
        Facet::Content => t!("filter.contents"),
        Facet::Tag => t!("tag.word"),
    }
    .into_owned()
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn live_filter_small_and_large_directories(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\f",
        vec![
            dir("docs"),
            file("alpha.txt", 1),
            file("beta.txt", 1),
            file("bravo.txt", 1),
        ],
    );
    fs.insert_many(r"C:\big", 100_000);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\f");
    wait_until(cx, &view, "load", loaded(r"C:\f"));

    cx.dispatch_action(FocusFilter);
    cx.simulate_input("bra");
    assert_eq!(view.update(cx, |v, _| view_names(v)), ["bravo.txt"]);
    // Enter opens the first match.
    cx.simulate_keystrokes("enter");
    wait_shell("file was not opened", || !shell.opened.lock().is_empty());
    assert_eq!(
        shell.opened.lock().as_slice(),
        [PathBuf::from(r"C:\f\bravo.txt")]
    );
    // Esc clears the filter and restores the full list.
    cx.simulate_keystrokes("escape");
    assert_eq!(view.update(cx, |v, _| view_names(v)).len(), 4);

    // 100k items: filtering runs in the background and the UI returns immediately.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\big"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load 100k items", loaded(r"C:\big"));
    cx.dispatch_action(FocusFilter);
    let t = Instant::now();
    cx.simulate_input("099999");
    assert!(t.elapsed() < Duration::from_millis(500));
    wait_until(cx, &view, "background filter", |v| {
        view_names(v) == ["file_099999.txt"]
    });
    // Down moves focus to the list and selects a result.
    cx.simulate_keystrokes("down");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("file_099999.txt")
    );
}

/// The folder's filter ignores case: "Heronite" finds `heronite#2.0.0#abc.zip` (a Scoop cache).
#[gpui::test]
fn live_filter_ignores_case(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\f",
        vec![file("heronite#2.0.0#abc.zip", 1), file("other.zip", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\f");
    wait_until(cx, &view, "load", loaded(r"C:\f"));

    cx.dispatch_action(FocusFilter);
    cx.simulate_input("Heronite");
    assert_eq!(
        view.update(cx, |v, _| view_names(v)),
        ["heronite#2.0.0#abc.zip"]
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_subfolders_and_open_location(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\proj",
        vec![dir("docs"), dir("src"), file("notes.txt", 1)],
    );
    fs.insert_dir(r"C:\proj\docs", vec![file("inner_report.md", 1)]);
    fs.insert_dir(r"C:\proj\src", vec![file("main.rs", 1), dir("deep")]);
    fs.insert_dir(r"C:\proj\src\deep", vec![file("report_gen.rs", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\proj");
    wait_until(cx, &view, "load", loaded(r"C:\proj"));

    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 2);
    let found = view.update(cx, |v, _| final_hits(v));
    assert!(
        found.contains(&r"docs\inner_report.md".to_string()),
        "{found:?}"
    );
    assert!(
        found.contains(&r"src\deep\report_gen.rs".to_string()),
        "{found:?}"
    );

    // Changing only the query doesn't rewalk.
    cx.simulate_input("_g");
    wait_until(cx, &view, "narrowed query", |v| {
        final_hits(v) == [r"src\deep\report_gen.rs"]
    });

    // Down into the list, then Shift+Enter: go to the containing folder and select the item.
    cx.simulate_keystrokes("down shift-enter");
    wait_until(
        cx,
        &view,
        "open containing folder",
        loaded(r"C:\proj\src\deep"),
    );
    view.update(cx, |v, _| {
        assert!(!v.search.mode, "changing folders should leave search");
        assert!(v.query.is_empty());
        assert_eq!(selected_name(v).as_deref(), Some("report_gen.rs"));
    });
}

/// "Select an item when the pointer rests on it" works in the results of "Search subfolders" as it
/// does in a folder's list (#1275): resting on a hit selects only that hit.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn resting_the_pointer_selects_a_search_hit(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\proj", vec![dir("docs"), dir("src")]);
    fs.insert_dir(r"C:\proj\docs", vec![file("a_report.md", 1)]);
    fs.insert_dir(r"C:\proj\src", vec![file("b_report.rs", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\proj");
    wait_until(cx, &view, "load", loaded(r"C:\proj"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 2);
    view.update(cx, |v, _| assert!(v.search.mode, "a subfolder search"));
    cx.update(|_, cx| {
        crate::prefs::apply(
            &crate::settings::Settings {
                single_click: true,
                point_to_select: true,
                ..crate::settings::Settings::default()
            },
            cx,
        );
    });
    let hits = view.update(cx, |v, _| final_hits(v));
    for ix in [1, 0, 1] {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let row = format!("row-{ix}");
        let bounds = cx
            .debug_bounds(Box::leak(row.into_boxed_str()))
            .expect("the hit's row is drawn");
        cx.simulate_mouse_move(
            bounds.center(),
            None::<gpui::MouseButton>,
            gpui::Modifiers::none(),
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1000));
        cx.run_until_parked();
        let selected: Vec<String> = view.update(cx, |v, _| {
            v.selected_hits()
                .iter()
                .map(|(_, hit)| hit.rel.to_string())
                .collect()
        });
        assert_eq!(selected, [hits[ix].clone()], "resting on hit {ix}");
    }
    cx.update(|_, cx| crate::prefs::apply(&crate::settings::Settings::default(), cx));
}

/// With a permanently hung subfolder, search still streams the results found so far and the UI
/// stays responsive.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_with_hung_subfolder_streams_partial_results(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\h", vec![dir("mnt"), file("target_here.txt", 1)]);
    fs.insert_dir(r"C:\h\mnt", vec![file("target_never.txt", 1)]);
    fs.hang(r"C:\h\mnt");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\h");
    wait_until(cx, &view, "load", loaded(r"C:\h"));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("target");
    wait_until(cx, &view, "partial results", |v| {
        v.search
            .results
            .as_ref()
            .is_some_and(|r| r.searching && r.hits.len() == 1)
    });
    // Can leave immediately while still searching.
    cx.simulate_keystrokes("escape");
    view.update(cx, |v, _| {
        assert!(!v.search.mode);
        assert_eq!(view_names(v).len(), 2);
    });
    fs.release_all();
}

/// Filter chips write the box text (and read it back); "Contents" searches this folder's files in
/// the background and in subfolders through the search service, with the matching line.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn filter_chips_and_content_search(cx: &mut TestAppContext) {
    use arke_core::index_query::Facet;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![
            dir("sub"),
            file("a.jpg", 1),
            file("memo.txt", 1),
            file("todo.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\c\sub", vec![file("deep.md", 1)]);
    fs.set_content(r"C:\c\memo.txt", b"pay the Invoice\n".to_vec());
    fs.set_content(r"C:\c\todo.txt", b"nothing\n".to_vec());
    fs.set_content(r"C:\c\sub\deep.md", b"# notes\nold invoice 7\n".to_vec());
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    cx.dispatch_action(FocusFilter);
    let chip = |cx: &mut VisualTestContext, facet: Facet, term: Option<&str>| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_facet(facet, term, window, cx));
        });
    };
    chip(cx, Facet::Type, Some("type:image"));
    assert_eq!(view.update(cx, |v, _| v.query.clone()), "type:image");
    wait_until(cx, &view, "type filter", |v| view_names(v) == ["a.jpg"]);
    chip(cx, Facet::Type, None);
    assert!(
        view.update(cx, |v, _| v.query.is_empty()),
        "removing the chip removes the term"
    );

    cx.simulate_input("invoice");
    cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_contents(window, cx)));
    assert_eq!(
        view.update(cx, |v, _| v.query.clone()),
        r#"content:"invoice""#
    );
    wait_until_ticking(cx, &view, "content matches in this folder", |v| {
        view_names(v) == ["memo.txt"] && !v.content_searching()
    });

    // Subfolders: the service reads the files and keeps the line.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_scope(crate::explorer::scope::Scope::Subfolders, cx);
            v.keep_filter_focus(window, cx);
        });
    });
    wait_until_ticking(cx, &view, "content matches in subfolders", |v| {
        final_hits(v).len() == 2
    });
    let lines: Vec<String> = view.update(cx, |v, _| {
        let mut lines: Vec<String> = v.search.results.as_ref().map_or_default(|r| {
            r.hits
                .iter()
                .filter_map(|h| h.snippet.as_deref().map(str::to_string))
                .collect()
        });
        lines.sort();
        lines
    });
    assert_eq!(lines, ["old invoice 7", "pay the Invoice"]);
}

/// In a network folder the content search reads several files at once: one slow file doesn't hold
/// up the others, and matches still show in the folder's order.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn network_content_search_reads_files_at_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];
    fs.insert_dir(
        r"\\nas\share",
        names.iter().map(|n| file(n, 1)).collect::<Vec<_>>(),
    );
    for name in names {
        fs.set_content(format!(r"\\nas\share\{name}"), b"the invoice\n".to_vec());
    }
    fs.hang(r"\\nas\share\a.txt");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"\\nas\share");
    wait_until(cx, &view, "load", loaded(r"\\nas\share"));
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("invoice");
    cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_contents(window, cx)));
    wait_until_ticking(cx, &view, "the others are read past the slow one", |v| {
        view_names(v) == ["b.txt", "c.txt", "d.txt"]
    });
    assert!(view.update(cx, |v, _| v.content_searching()));
    fs.release_all();
    wait_until_ticking(cx, &view, "the slow one lands in its place", |v| {
        view_names(v) == names && !v.content_searching()
    });
}

/// Content search reads the text inside Word documents and PDFs, in this folder and subfolders.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn content_search_finds_text_inside_documents(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![
            dir("sub"),
            file("letter.docx", 1),
            file("other.docx", 1),
            file("notes.txt", 1),
        ],
    );
    fs.insert_dir(r"C:\c\sub", vec![file("scan.pdf", 1)]);
    let docx = |text: &str| {
        arke_core::office::fixtures::docx(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"))
    };
    fs.set_content(r"C:\c\letter.docx", docx("Please pay Invoice 12"));
    fs.set_content(r"C:\c\other.docx", docx("nothing to see"));
    fs.set_content(r"C:\c\notes.txt", b"nothing".to_vec());
    fs.set_content(
        r"C:\c\sub\scan.pdf",
        arke_core::pdf_text::fixtures::pdf(&[&["cover page"], &["發票 invoice 13"]], true),
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("invoice");
    cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_contents(window, cx)));
    wait_until_ticking(cx, &view, "document matches in this folder", |v| {
        view_names(v) == ["letter.docx"] && !v.content_searching()
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_scope(crate::explorer::scope::Scope::Subfolders, cx);
            v.keep_filter_focus(window, cx);
        });
    });
    wait_until_ticking(cx, &view, "document matches in subfolders", |v| {
        final_hits(v).len() == 2
    });
    let mut found: Vec<(String, String)> = view.update(cx, |v, _| {
        v.search.results.as_ref().map_or_default(|r| {
            r.hits
                .iter()
                .map(|h| {
                    (
                        h.rel.to_string(),
                        h.snippet.as_deref().unwrap_or_default().to_string(),
                    )
                })
                .collect()
        })
    });
    found.sort();
    assert_eq!(
        found,
        [
            (
                "letter.docx".to_string(),
                "Please pay Invoice 12".to_string()
            ),
            (r"sub\scan.pdf".to_string(), "發票 invoice 13".to_string()),
        ]
    );
}

/// Files a content search couldn't look into are said beside what it found, in this folder and in
/// subfolders: a match missing from them would go unnoticed otherwise.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_content_search_says_which_files_it_couldnt_search(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![dir("sub"), file("broken.docx", 1), file("memo.txt", 1)],
    );
    fs.insert_dir(r"C:\c\sub", vec![file("torn.xlsx", 1)]);
    fs.set_content(r"C:\c\memo.txt", b"the invoice".to_vec());
    for broken in [r"C:\c\broken.docx", r"C:\c\sub\torn.xlsx"] {
        fs.set_content(broken, b"PK\x03\x04 and nothing more".to_vec());
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\c");
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    super::screen::connect(cx);
    let says = |cx: &mut VisualTestContext, files: usize| {
        let note = tn!("info.unsearched", files).into_owned();
        let screen = super::screen::Screen::read(cx);
        screen.nodes().any(|node| node.label().contains(&note))
    };
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("invoice");
    cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_contents(window, cx)));
    wait_until_ticking(cx, &view, "searched this folder", |v| {
        view_names(v) == ["memo.txt"] && !v.content_searching()
    });
    assert!(says(cx, 1), "one in this folder");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_scope(crate::explorer::scope::Scope::Subfolders, cx);
            v.keep_filter_focus(window, cx);
        });
    });
    wait_until_ticking(cx, &view, "searched the subfolders", |v| {
        final_hits(v).len() == 1
    });
    assert!(says(cx, 2), "two with the subfolders");
}

/// The search panel shows the keys that choose each scope under its segments (#1033).
#[gpui::test]
fn the_search_panel_shows_the_scope_keys(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\"));
    cx.dispatch_action(FocusFilter);
    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    let group = cx
        .debug_bounds("scope-group")
        .expect("the scopes are drawn");
    let keys = cx.debug_bounds("scope-keys").expect("their keys are drawn");
    assert!(keys.top() >= group.bottom(), "under the segments");
    assert!(keys.size.width > gpui::px(0.), "{keys:?}");
}

/// Ctrl+K goes straight to whole-computer search from anywhere, the cursor in the search box and
/// the typed text kept (#44); Ctrl+Shift+F goes back to subfolders.
#[gpui::test]
fn ctrl_k_searches_the_whole_computer(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:	", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:	");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:	"));
    let in_box = in_search_box;
    assert!(!in_box(cx));
    cx.simulate_keystrokes("ctrl-k");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    assert!(in_box(cx), "the cursor is in the search box");
    cx.simulate_input("report");
    view.update(cx, |v, _| assert_eq!(v.query, "report"));
    cx.simulate_keystrokes("ctrl-shift-f");
    view.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Subfolders);
        assert_eq!(v.query, "report", "the text stays");
    });
    cx.simulate_keystrokes("ctrl-k");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    // Ctrl+F with the cursor already in the box goes back to this folder (#388).
    cx.simulate_keystrokes("ctrl-f");
    view.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Here);
        assert_eq!(v.query, "report", "the text stays");
    });
    assert!(in_box(cx));
}

/// #388: Ctrl+F from this PC or subfolders with the cursor in the box (and the scope strip open)
/// returns to this folder; from the list it only focuses the box and the scope stays.
#[gpui::test]
fn ctrl_f_in_the_box_returns_to_this_folder(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let in_box = in_search_box;
    cx.simulate_keystrokes("ctrl-f");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    assert!(in_box(cx));
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    assert!(in_box(cx));
    // Pressed again in this folder: only selects the box's text, the scope stays.
    cx.simulate_keystrokes("ctrl-f");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    // Subfolders too.
    cx.simulate_keystrokes("ctrl-shift-f");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Subfolders));
    cx.simulate_keystrokes("ctrl-f");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    // From the list: focus the box, scope unchanged.
    cx.simulate_keystrokes("ctrl-k down");
    cx.run_until_parked();
    assert!(!in_box(cx), "Down moved the cursor to the list");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    cx.simulate_keystrokes("ctrl-f");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    assert!(in_box(cx));
}

/// Whole-PC search: network locations added by the user have their own index, and their results
/// merge with local ones. Removing a location drops its results.
/// Searching file contents below a network location that "this PC" search indexes takes the files
/// from its index: the share isn't walked again, only the files that qualify are read.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn content_search_on_an_indexed_share_uses_the_index(cx: &mut TestAppContext) {
    use crate::global_search::{GlobalSearch, Roots};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![]);
    fs.insert_dir(r"\\nas\share", vec![dir("team")]);
    fs.insert_dir(
        r"\\nas\share\team",
        vec![file("memo.txt", 1), file("todo.txt", 1)],
    );
    fs.set_content(r"\\nas\share\team\memo.txt", b"pay the invoice\n".to_vec());
    fs.set_content(r"\\nas\share\team\todo.txt", b"nothing\n".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"\\nas\share");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"\\nas\share"));
    let global = cx.update(|_, cx| {
        GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        )
    });
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.global_search = true;
                    st.search_network = vec![PathBuf::from(r"\\nas\share")];
                    // The list's own folder sizes read the share's folders in the background
                    // whenever they get to it; only what the search reads is counted below.
                    st.folder_sizes = false;
                },
                cx,
            );
        });
    });
    wait(cx, "network index not built", |cx| {
        global.update(cx, |g, _| {
            g.net
                .iter()
                .any(|n| n.status.count == Some(4) && n.status.scanning.is_none())
        })
    });
    // A walk of the share lists its subfolder; the list showing the share itself may list the
    // share again whenever it refreshes, which says nothing about the search.
    let team = Path::new(r"\\nas\share\team");
    let listed = fs.listings_of(team);
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("invoice");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.toggle_contents(window, cx);
            v.set_scope(crate::explorer::scope::Scope::Subfolders, cx);
            v.keep_filter_focus(window, cx);
        });
    });
    wait_until_ticking(cx, &view, "content match from the index", |v| {
        final_hits(v) == [r"team\memo.txt"]
    });
    assert_eq!(
        fs.listings_of(team),
        listed,
        "the share wasn't walked again"
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn whole_computer_search_includes_chosen_network_locations(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    use crate::global_search::{GlobalSearch, Roots};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![]);
    fs.insert_dir(r"C:\docs", vec![file("report-local.txt", 1)]);
    fs.insert_dir(r"\nas\share", vec![dir("team")]);
    fs.insert_dir(r"\nas\share\team", vec![file("report-nas.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let global = cx.update(|_, cx| {
        GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        )
    });
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.global_search = true;
                    st.search_network = vec![PathBuf::from(r"\nas\share")];
                },
                cx,
            );
        });
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("report");
    // Into the search panel, End: the last scope (this PC).
    cx.simulate_keystrokes("alt-down");
    cx.simulate_keystrokes("end");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Computer));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let mut hits = view.update(cx, |v, _| final_hits(v));
        hits.sort();
        if hits
            == [
                r"C:\docs\report-local.txt",
                r"\nas\share\team\report-nas.txt",
            ]
        {
            break;
        }
        let count = global.update(cx, |g, _| g.status.count);
        assert!(Instant::now() < deadline, "not found: {hits:?} {count:?}");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Removed in settings: network results no longer appear.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.search_network.clear(), cx));
    });
    assert!(global.update(cx, |g, _| g.net.is_empty()));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let hits = view.update(cx, |v, _| final_hits(v));
        if hits == [r"C:\docs\report-local.txt"] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "network results still shown: {hits:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Search box scope: this folder, subfolders, whole PC (index) from the search panel, keeping the
/// query.
/// Whole-PC results open with Enter in the default app; Shift+Enter opens the containing folder
/// and selects the item. Ctrl+T lists only locations, not files.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_box_scopes_reach_the_whole_computer(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    use crate::global_search::{GlobalSearch, Roots};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![Entry::new("one", EntryKind::Dir, 0, None, 0)]);
    fs.insert_dir(r"C:\t\one", vec![]);
    fs.insert_dir(
        r"C:\deep\reports",
        vec![
            Entry::new("quarterly-report-2026.pdf", EntryKind::File, 1, None, 0),
            Entry::new("other.txt", EntryKind::File, 1, None, 0),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let global = cx.update(|_, cx| {
        GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        )
    });
    assert!(!global.update(cx, |g, _| g.enabled()), "off by default");

    // This folder, subfolders, whole PC; the query stays.
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("quarterly");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    // Alt+Down goes into the search panel, onto the selected scope; Right selects the next one.
    cx.simulate_keystrokes("alt-down");
    cx.simulate_keystrokes("right");
    wait_until(cx, &view, "nothing found in subfolders", |v| {
        v.scope() == Scope::Subfolders && v.search.results.as_ref().is_some_and(|r| !r.searching)
    });
    view.update(cx, |v, _| assert!(final_hits(v).is_empty()));
    cx.simulate_keystrokes("right");
    view.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Computer);
        assert_eq!(v.query, "quarterly");
        assert!(v.search.results.is_none(), "index not enabled yet");
    });
    // Left goes back, Right forward again; typing goes on into the box, Esc closes the panel.
    cx.simulate_keystrokes("left");
    view.update(cx, |v, _| assert_eq!(v.scope(), Scope::Subfolders));
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("escape");

    // Enabled: results appear on their own once the index is built (full paths).
    cx.update(|_, cx| GlobalSearch::enable(cx));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let hits = view.update(cx, |v, _| final_hits(v));
        if hits == [r"C:\deep\reports\quarterly-report-2026.pdf"] {
            break;
        }
        let status = global.update(cx, |g, _| g.status);
        assert!(Instant::now() < deadline, "not found: {hits:?} {status:?}");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Enter opens with the default app.
    cx.simulate_keystrokes("enter");
    let file = PathBuf::from(r"C:\deep\reports\quarterly-report-2026.pdf");
    wait_shell("open file", || shell.opened.lock().contains(&file));

    // Down into the list, Shift+Enter: open the containing folder and select the item.
    cx.simulate_keystrokes("down shift-enter");
    wait_until(cx, &view, "file selected", |v| {
        loaded(r"C:\deep\reports")(v) && selected_names(v) == ["quarterly-report-2026.pdf"]
    });
    view.update(cx, |v, _| {
        assert_eq!(
            v.scope(),
            Scope::Here,
            "scope should reset to this folder after changing folders"
        );
        assert!(v.query.is_empty());
    });

    // Ctrl+T doesn't list files.
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.simulate_input("quarterly");
    cx.run_until_parked();
    let labels = ws.update(cx, |ws, cx| {
        ws.palette.open.as_ref().unwrap().0.read(cx).row_labels()
    });
    assert!(
        !labels.iter().any(|l| l.contains("quarterly-report-2026")),
        "{labels:?}"
    );
}

/// The search panel works from the keyboard: Tab from the box onto the scopes, arrows between
/// rows, Enter opens a filter's menu and picks, Delete removes the filter, Space switches
/// Contents (the box takes focus to type), letters go on into the box, Esc closes the panel.
#[gpui::test]
fn search_panel_keyboard(cx: &mut TestAppContext) {
    use crate::explorer::scope::{PanelItem, Scope};
    use arke_core::index_query::Facet;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\k",
        vec![dir("old"), file("a.jpg", 1), file("memo.txt", 1)],
    );
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    cx.dispatch_action(FocusFilter);
    cx.run_until_parked();
    let state = panel_read;
    let on = |item| (true, Some(panel_name(item)), None);
    let menu = |facet, row| Some((filter_name(facet), Some(row)));

    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    assert_eq!(state(cx), on(PanelItem::Scope(Scope::Here)));
    cx.simulate_keystrokes("down");
    assert_eq!(state(cx), on(PanelItem::Filter(Facet::Type)));
    // Enter opens the menu on "Any type"; Images is three rows down.
    cx.simulate_keystrokes("enter");
    assert_eq!(state(cx).2, menu(Facet::Type, 0));
    cx.simulate_keystrokes("down down down");
    assert_eq!(state(cx).2, menu(Facet::Type, 3));
    cx.simulate_keystrokes("enter");
    assert_eq!(view.update(cx, |v, _| v.query.clone()), "type:image");
    assert_eq!(
        state(cx),
        on(PanelItem::Filter(Facet::Type)),
        "the menu closes, focus stays on its button"
    );
    wait_until(cx, &view, "type filter", |v| view_names(v) == ["a.jpg"]);
    // Right to Clear filters (shown while a filter is set), Delete on a filter removes it.
    cx.simulate_keystrokes("right right right");
    assert_eq!(state(cx).1, Some(panel_name(PanelItem::ClearFilters)));
    cx.simulate_keystrokes("left left left delete");
    assert!(view.update(cx, |v, _| v.query.is_empty()));

    // Down to Contents (Tab would leave the panel: it is one stop), Space: the box takes focus
    // inside the empty quotes.
    cx.simulate_keystrokes("down");
    assert_eq!(state(cx).1, Some(panel_name(PanelItem::Contents)));
    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.query.clone()), r#"content:"""#);
    assert!(!state(cx).0, "focus is back in the box");
    // Nothing to look for yet: the list stays as it was, folders too (#2353).
    wait_until(cx, &view, "the whole folder", |v| {
        view_names(v) == ["old", "a.jpg", "memo.txt"]
    });
    cx.simulate_input("memo");
    assert_eq!(view.update(cx, |v, _| v.query.clone()), r#"content:"memo""#);

    // Letters typed in the panel go on into the box; Esc in the panel closes it.
    cx.simulate_keystrokes("alt-down");
    assert!(state(cx).0);
    cx.simulate_keystrokes("x");
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.query.clone()),
        r#"content:"memo"x"#
    );
    assert!(!state(cx).0);
    cx.simulate_keystrokes("alt-down escape");
    cx.run_until_parked();
    assert!(!state(cx).0);
    assert!(!panel_shown(cx), "Esc closes the panel");
}

/// "This PC" puts the copy the user opens first among same-name results, until the history is
/// cleared or turned off.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn whole_pc_results_put_what_you_open_first(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    use crate::global_search::{GlobalSearch, Roots};
    use crate::search_history::SearchHistory;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![]);
    for dir in [r"C:\a", r"C:\b", r"C:\c\deep\er"] {
        fs.insert_dir(dir, vec![file("README.md", 1)]);
    }
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.update(|_, cx| {
        GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        );
        GlobalSearch::enable(cx);
    });
    let deep = r"C:\c\deep\er\README.md";
    let search = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_scope(Scope::Computer, cx);
                v.keep_filter_focus(window, cx);
                v.run_global(cx);
            });
        });
    };
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("readme");
    search(cx);
    wait_until(cx, &view, "all three found", |v| final_hits(v).len() == 3);
    assert_ne!(view.update(cx, |v, _| final_hits(v))[0], deep);

    // Opened once: first.
    cx.update(|_, cx| SearchHistory::record(Path::new(deep), false, cx));
    search(cx);
    wait_until(cx, &view, "the opened one first", |v| {
        final_hits(v).first().map(String::as_str) == Some(deep)
    });

    // Off in settings: ignored (and nothing new is recorded).
    let set_history = |cx: &mut VisualTestContext, on: bool| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx)
                .update(cx, |s, cx| s.update(|st| st.search_history = on, cx));
        });
    };
    set_history(cx, false);
    search(cx);
    wait_until(cx, &view, "history off", |v| {
        final_hits(v).len() == 3 && final_hits(v)[0] != deep
    });
    set_history(cx, true);
    search(cx);
    wait_until(cx, &view, "history back on", |v| {
        final_hits(v).first().map(String::as_str) == Some(deep)
    });

    // Cleared: back to the plain order.
    cx.update(|_, cx| SearchHistory::global(cx).update(cx, SearchHistory::clear));
    search(cx);
    wait_until(cx, &view, "history cleared", |v| {
        final_hits(v).len() == 3 && final_hits(v)[0] != deep
    });
    assert_eq!(
        cx.update(|_, cx| SearchHistory::global(cx).read(cx).len()),
        0
    );
}

/// While the whole-PC index is built with no finished one (first run, or after an update changed
/// its format), results found so far say they may be incomplete, and a search that finds
/// nothing yet shows the indexing state rather than "no matches". Both go once it is built.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn whole_pc_results_say_when_the_index_is_still_being_built(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    use crate::global_search::{GlobalSearch, Roots};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![]);
    fs.insert_dir(r"C:\a", vec![file("found.txt", 1)]);
    // The walk hands searches a copy of what it has after a folder is listed, at most every 2 s
    // (outside arke-core's own tests): C:\b, listed after 2.5 s, publishes C:\a's file. Listed in
    // this order (even with one walker thread), the hung C:\slow comes last.
    fs.insert_dir(r"C:\b", vec![file("other.txt", 1)]);
    fs.set_delay(r"C:\b", Duration::from_millis(2500));
    fs.insert_dir(r"C:\slow", vec![file("late.txt", 1)]);
    fs.hang(r"C:\slow");
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    cx.update(|_, cx| {
        GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn arke_core::Fs>,
            Arc::clone(&shell) as Arc<dyn crate::shell::Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            cx,
        );
        GlobalSearch::enable(cx);
    });
    let incomplete = t!("scope.results_incomplete").into_owned();
    let search = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_scope(Scope::Computer, cx);
                v.keep_filter_focus(window, cx);
                v.run_global(cx);
            });
        });
    };
    let state = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.update(cx, |v, cx| (v.info_parts(cx), v.shows_building_state(cx))))
    };
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("found");

    // Found so far: listed, marked as possibly incomplete.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        search(cx);
        cx.run_until_parked();
        if view.update(cx, |v, _| final_hits(v)) == [r"C:\a\found.txt"] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for partial results"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let (parts, building) = state(cx);
    assert!(parts.contains(&incomplete), "{parts:?}");
    assert!(!building, "results are listed");

    // Not walked yet: the indexing state, not "no matches".
    cx.simulate_keystrokes("backspace backspace backspace backspace backspace");
    cx.simulate_input("late");
    search(cx);
    wait_until(cx, &view, "searched", |v| {
        v.search.results.as_ref().is_some_and(|r| !r.searching)
    });
    let (parts, building) = state(cx);
    assert!(building);
    assert!(
        !parts.contains(&incomplete),
        "nothing listed to mark: {parts:?}"
    );

    // Built: plain results again.
    fs.release_all();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        search(cx);
        cx.run_until_parked();
        if view.update(cx, |v, _| final_hits(v)) == [r"C:\slow\late.txt"]
            && !state(cx).1
            && !state(cx).0.contains(&incomplete)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the built index"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// When nothing in this folder matches, the empty state offers wider scopes; the query is kept.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn no_filter_match_offers_wider_scopes(cx: &mut TestAppContext) {
    use crate::explorer::scope::Scope;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\w", vec![dir("sub"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\w\sub", vec![file("needle.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("needle");
    wait_until(cx, &view, "no filter match", |v| view_names(v).is_empty());
    // This folder: offers "search subfolders" and "search whole PC"; pressing one switches scope.
    view.update(cx, |v, cx| {
        assert!(v.widen_buttons(cx).is_some());
        v.set_scope(Scope::Subfolders, cx);
    });
    wait_until(cx, &view, "found in subfolders", |v| {
        v.scope() == Scope::Subfolders && final_hits(v) == [r"sub\needle.txt"]
    });
    view.update(cx, |v, _| assert_eq!(v.query, "needle"));
}

/// A filter's menu closes on a press anywhere outside it, like any menu: blank space in the
/// panel, another filter (whose menu opens instead) or its own button.
#[gpui::test]
fn filter_menu_closes_on_a_press_outside(cx: &mut TestAppContext) {
    use arke_core::index_query::Facet;
    use gpui::{Modifiers, point, px};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\k", vec![file("a.jpg", 1), file("memo.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    cx.dispatch_action(FocusFilter);
    cx.run_until_parked();
    let menu = |cx: &mut VisualTestContext| panel_read(cx).2.map(|(name, _)| name);
    let geometry = |cx: &mut VisualTestContext, facet| {
        let (panel, button) = view.update(cx, |v, _| v.panel_geometry_for_test(facet));
        (panel.expect("panel drawn"), button.expect("button drawn"))
    };
    let (panel, type_button) = geometry(cx, Facet::Type);
    let (_, size_button) = geometry(cx, Facet::Size);
    let click = |cx: &mut VisualTestContext, at| {
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    };

    click(cx, type_button.center());
    assert_eq!(menu(cx), Some(filter_name(Facet::Type)));
    // Blank space at the panel's top right corner, in its padding.
    click(cx, point(panel.right() - px(24.), panel.top() + px(8.)));
    assert_eq!(menu(cx), None, "blank space in the panel");
    assert!(panel_shown(cx), "the panel stays");
    assert!(panel_read(cx).0, "it keeps the keyboard");

    click(cx, type_button.center());
    click(cx, size_button.center());
    assert_eq!(
        menu(cx),
        Some(filter_name(Facet::Size)),
        "another filter opens its menu"
    );
    click(cx, size_button.center());
    assert_eq!(menu(cx), None, "its own button closes it");
    // Also at the button's right end: the measured button is the button itself, not shifted by
    // its padding (a press there left the menu open).
    click(cx, type_button.center());
    click(
        cx,
        point(type_button.right() - px(2.), type_button.center().y),
    );
    assert_eq!(menu(cx), None, "its own button's right end closes it");
}

/// Tab passes the search panel by, as File Explorer's search box does (#795): a screen reader
/// user tabbing round reaches the files. Enter in the empty box, or
/// Alt+Down, moves into the panel instead, and Esc closes it.
#[gpui::test]
fn tab_passes_the_search_panel_by(cx: &mut TestAppContext) {
    use crate::explorer::scope::{PanelItem, Scope};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\k", vec![file("a.txt", 1), file("b.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\k");
    wait_until(cx, &view, "load", loaded(r"C:\k"));
    let on = (true, Some(panel_name(PanelItem::Scope(Scope::Here))), None);

    cx.dispatch_action(FocusFilter);
    cx.run_until_parked();
    assert!(panel_shown(cx), "the panel shows under the focused box");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    // On to the list is the workspace's part (`sidebar_keys.rs`); this view has none.
    assert!(!panel_read(cx).0, "Tab doesn't stop in the panel");

    cx.dispatch_action(FocusFilter);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        panel_read(cx),
        on,
        "Enter in the empty box goes into the panel"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!panel_shown(cx), "Esc closes the panel");
    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    assert_eq!(panel_read(cx), on, "Alt+Down goes into the panel");
}
