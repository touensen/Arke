// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: an item looks the same whatever view draws it. One table of items (hidden,
//! protected, dot name, cut, shortcut, link, folder with an icon of its own, known folder, each
//! cloud state, long name, program) goes through every view, and each draws the same marks of
//! them (`explorer/view/decor.rs`).

use std::collections::BTreeSet;

use gpui::{Modifiers, px, size};

use super::*;
use crate::explorer::{ViewMode, drawn};
use crate::settings::{Settings, SettingsStore};

const DIR: &str = r"C:\deco";

const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const READONLY: u32 = 0x1;
/// A cloud placeholder has a reparse point; a plain file in a sync root is one not synced.
const REPARSE: u32 = 0x400;
const PINNED: u32 = 0x8_0000;
const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// What a view has room for, or reads, of the marks in the table.
#[derive(Clone, Copy)]
struct Room {
    /// Icons big enough for the default app's badge.
    app: bool,
    /// The folder's cloud states.
    cloud: bool,
}

/// Every item of the table: its entry, its name as shown while extensions are hidden, and its
/// marks, those a view may have no room for included.
fn table() -> Vec<(Entry, String, &'static [&'static str])> {
    let folder = |name: &str, attributes| Entry::new(name, EntryKind::Dir, 0, None, attributes);
    let file = |name: &str, attributes| Entry::new(name, EntryKind::File, 1, None, attributes);
    let long = format!("long zq {}", "x".repeat(200));
    let row = |entry: Entry, shown: &str, marks: &'static [&'static str]| {
        (entry, shown.to_owned(), marks)
    };
    vec![
        row(
            folder("covers zq", REPARSE | READONLY),
            "covers zq",
            &["icon: own", "cloud: Local"],
        ),
        // Downloads, moved here: shown by its own name wherever it is (#1820).
        row(
            folder("downloads zq", REPARSE),
            "Downloads",
            &["icon: Downloads", "cloud: Local"],
        ),
        row(
            folder(".dot zq", REPARSE),
            ".dot zq",
            &["icon: type", "cloud: Local", "dimmed"],
        ),
        row(
            Entry::new(
                "jump zq",
                EntryKind::Link { is_dir: true },
                0,
                None,
                REPARSE,
            ),
            "jump zq",
            &["icon: type", "cloud: Local", "link arrow"],
        ),
        row(
            file("hidden zq.txt", REPARSE | HIDDEN),
            "hidden zq",
            &["icon: type", "cloud: Local", "dimmed", "app badge"],
        ),
        row(
            file("protected zq.sys", REPARSE | HIDDEN | SYSTEM),
            "protected zq",
            &["icon: type", "cloud: Local", "dimmed"],
        ),
        row(
            file("cut zq.txt", REPARSE),
            "cut zq",
            &["icon: type", "cloud: Local", "cut", "app badge"],
        ),
        row(
            file("shortcut zq.lnk", REPARSE),
            "shortcut zq",
            &["icon: own", "cloud: Local"],
        ),
        row(
            file("program zq.exe", REPARSE),
            "program zq",
            &["icon: own", "cloud: Local"],
        ),
        row(
            file("online zq.txt", REPARSE | RECALL_ON_DATA_ACCESS),
            "online zq",
            &["icon: type", "cloud: OnlineOnly", "app badge"],
        ),
        row(
            file("busy zq.txt", REPARSE),
            "busy zq",
            &["icon: type", "cloud: Syncing", "app badge"],
        ),
        row(
            file("fresh zq.txt", 0),
            "fresh zq",
            &["icon: type", "cloud: NotSynced", "app badge"],
        ),
        row(
            file("kept zq.txt", REPARSE | PINNED),
            "kept zq",
            &["icon: type", "cloud: Pinned", "app badge"],
        ),
        row(
            file(&format!("{long}.txt"), REPARSE),
            &long,
            &["icon: type", "cloud: Local", "app badge"],
        ),
    ]
}

/// The marks each item of the table is to be drawn with in a view with `room`.
fn expected(room: Room) -> drawn::Drawn {
    table()
        .into_iter()
        .map(|(entry, shown, marks)| {
            let marks: BTreeSet<String> = marks
                .iter()
                .filter(|mark| match **mark {
                    "app badge" => room.app,

                    mark => room.cloud || !mark.starts_with("cloud: "),
                })
                .map(|mark| (*mark).to_owned())
                .chain(std::iter::once(format!("name: {shown}")))
                .collect();
            (entry.name.to_string(), marks)
        })
        .collect()
}

fn change_settings(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

/// The table's folder in Details, with everything hidden shown, extensions hidden, its cloud
/// states read and one item cut.
fn open(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, table().into_iter().map(|(entry, ..)| entry).collect());
    for (entry, ..) in table() {
        if entry.is_dir_like() {
            // Only a folder inside: with a file, the folder's icon would show that.
            let inside = Entry::new("in", EntryKind::Dir, 0, None, 0);
            fs.insert_dir(Path::new(DIR).join(&*entry.name), vec![inside]);
        }
    }
    fs.set_content(
        r"C:\deco\covers zq\desktop.ini",
        b"[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n".to_vec(),
    );
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Downloads".into(),
        path: PathBuf::from(r"C:\deco\downloads zq"),
        kind: PlaceKind::Folder(KnownFolder::Downloads),
    });
    shell.app_icon_types.lock().push("txt".to_owned());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        syncing: vec![Arc::from("busy zq.txt")],
        not_synced: Vec::new(),
    };
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), DIR);
    cx.simulate_resize(size(px(1600.), px(1000.)));
    wait_until(cx, &view, "load", loaded(DIR));
    change_settings(cx, |s| {
        s.show_hidden = true;
        s.hide_dotfiles = true;
        s.show_protected = true;
        s.show_extensions = false;
    });
    let count = table().len();
    wait_until(cx, &view, "every item", |v| view_names(v).len() == count);
    wait_until(cx, &view, "places", |v| v.places.len() > 1);
    wait_until(cx, &view, "cloud states", |v| {
        v.cloud.sync_of("busy zq.txt") == Some(arke_core::entry::CloudSync::Syncing)
    });

    let at = name_at(cx, "name:cut zq.txt");
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_keystrokes("ctrl-x");
    wait_shell("cut", || shell.clipboard().is_some_and(|c| c.cut));
    let names = [Arc::<str>::from("cut zq.txt")];
    let deadline = Instant::now() + Duration::from_secs(10);
    while view.update(cx, |v, cx| v.cut_flags(&names, cx)) != [true] {
        assert!(Instant::now() < deadline, "the cut marks");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    (view, cx)
}

/// Draws until every item of the table wears its marks (icons load in the background), or fails
/// naming the items that don't.
fn draws_the_table(cx: &mut VisualTestContext, room: Room) {
    let want = expected(room);
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        drawn::take();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let mut got = drawn::take();
        got.retain(|name, _| want.contains_key(name));
        // The search's own mark, on the word that found them.
        for marks in got.values_mut() {
            marks.retain(|mark| !mark.starts_with("found: "));
        }
        if got == want {
            return;
        }
        if Instant::now() >= deadline {
            let wrong: Vec<String> = want
                .iter()
                .filter(|(name, marks)| got.get(*name) != Some(*marks))
                .map(|(name, marks)| format!("{name}: {:?}, not {marks:?}", got.get(name)))
                .collect();
            panic!("drawn without their marks:\n{}", wrong.join("\n"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Shows the table's folder as `mode`.
fn show(view: &Entity<Explorer>, cx: &mut VisualTestContext, mode: ViewMode) {
    view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.view_mode), mode);
}

/// A row of names and small icons.
const ROW: Room = Room {
    app: false,
    cloud: true,
};
/// A tile.
const TILE: Room = Room { app: true, ..ROW };

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn details_draws_every_mark(cx: &mut TestAppContext) {
    let (_view, cx) = open(cx);
    draws_the_table(cx, ROW);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_list_view_draws_every_mark(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    show(&view, cx, ViewMode::List);
    draws_the_table(cx, ROW);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_icon_views_draw_every_mark(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    show(&view, cx, ViewMode::Icons);
    draws_the_table(cx, TILE);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_photo_wall_draws_every_mark(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    show(&view, cx, ViewMode::Photos);
    draws_the_table(cx, TILE);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_results_draw_every_mark(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("zq");
    let count = table().len();
    wait_until(cx, &view, "the hits", |v| final_hits(v).len() == count);
    draws_the_table(cx, ROW);
}

/// A hit from a folder below the one shown: no sync state was read for it, so it says it is
/// online-only, which its attributes tell, and nothing else (a plain file there may not be synced
/// at all).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_hit_from_another_folder_says_only_that_it_is_online(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let file = |name: &str, attributes| Entry::new(name, EntryKind::File, 1, None, attributes);
    fs.insert_dir(
        r"C:\cloudy",
        vec![
            Entry::new("sub", EntryKind::Dir, 0, None, REPARSE),
            file("here zq.txt", REPARSE),
        ],
    );
    fs.insert_dir(
        r"C:\cloudy\sub",
        vec![
            file("deep zq.txt", 0),
            file("far zq.txt", REPARSE | RECALL_ON_DATA_ACCESS),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    let (view, cx) = setup(cx, fs, shell, r"C:\cloudy");
    wait_until(cx, &view, "load", loaded(r"C:\cloudy"));
    wait_until(cx, &view, "the sync root", |v| {
        v.in_cloud(Path::new(r"C:\cloudy"))
    });
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("zq");
    wait_until(cx, &view, "the hits", |v| final_hits(v).len() == 3);
    let marks = frame(cx);
    assert_eq!(cloud_of(&marks, "far zq.txt"), ["cloud: OnlineOnly"]);
    assert_eq!(cloud_of(&marks, "here zq.txt"), ["cloud: Local"]);
    assert!(cloud_of(&marks, "deep zq.txt").is_empty());
}

/// The cloud state `frame` drew of the item `name`, if any.
fn cloud_of(frame: &drawn::Drawn, name: &str) -> Vec<String> {
    frame[name]
        .iter()
        .filter(|mark| mark.starts_with("cloud: "))
        .cloned()
        .collect()
}

/// The Size column of the results shows a folder's size that is known already: the list worked it
/// out before the search. None is walked for a hit.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_results_show_the_folder_sizes_known(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\sized", vec![dir("docs"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\sized\docs", vec![file("big.bin", 5000)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\sized");
    wait_until(cx, &view, "load", loaded(r"C:\sized"));
    wait_until(cx, &view, "the folder's size", |v| {
        v.folder_size("docs")
            == FolderSize::Known {
                bytes: 5000,
                fresh: true,
            }
    });
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("docs");
    wait_until(cx, &view, "the hit", |v| final_hits(v) == ["docs"]);
    frame(cx);
    let size = arke_core::format::format_size_column(5000);
    let cell: &'static str = format!("size:docs:{size}").leak();
    assert!(cx.debug_bounds(cell).is_some(), "{cell} is drawn");
}

/// With check boxes on, the results have them too: a click on one takes its hit in or out of the
/// selection and opens nothing, and the header's checks all or none.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn search_results_have_check_boxes(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\checked",
        vec![
            file("one zq.txt", 1),
            file("three zq.txt", 1),
            file("two zq.txt", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\checked");
    wait_until(cx, &view, "load", loaded(r"C:\checked"));
    change_settings(cx, |s| s.show_checkboxes = true);
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("zq");
    wait_until(cx, &view, "the hits", |v| final_hits(v).len() == 3);
    frame(cx);
    let selected = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.search_selected_count());
    // The first hit counts as selected until the user picks one.
    assert_eq!(selected(cx), 1);
    let second = cx
        .debug_bounds("item-check-1")
        .expect("the second hit's check box");
    cx.simulate_click(second.center(), Modifiers::none());
    assert_eq!(selected(cx), 2, "checked beside the first");
    cx.simulate_click(second.center(), Modifiers::none());
    assert_eq!(selected(cx), 1, "and taken out again");

    click_drawn(cx, "header-check");
    assert_eq!(selected(cx), 3, "the header checks every hit");
    click_drawn(cx, "header-check");
    assert_eq!(selected(cx), 0, "and none");
}

/// The column view's current column, and the parent column beside it once inside one of the
/// folders. The parent's cloud states aren't read, so it shows none.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn both_columns_draw_every_mark(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    show(&view, cx, ViewMode::Columns);
    draws_the_table(cx, ROW);
    let inside = r"C:\deco\covers zq";
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(inside), NavKind::New, cx);
    });
    wait_until(cx, &view, "inside", loaded(inside));
    let count = table().len();
    wait_until(cx, &view, "the parent column", |v| {
        v.parent_column_names().len() == count
    });
    let room = Room {
        cloud: false,
        ..ROW
    };
    draws_the_table(cx, room);
}

/// The marks drawn in a fresh frame.
fn frame(cx: &mut VisualTestContext) -> drawn::Drawn {
    drawn::take();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    drawn::take()
}

/// The items `frame` drew with `mark`.
fn with_mark(frame: drawn::Drawn, mark: &str) -> Vec<String> {
    frame
        .into_iter()
        .filter(|(_, marks)| marks.contains(mark))
        .map(|(name, _)| name)
        .collect()
}

/// A picture fills its tile on the photo wall: its cloud state is in the tile's corner, over it,
/// and a hidden one is faded itself, as its name only shows under the pointer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_photo_on_the_wall_shows_its_cloud_state_and_that_it_is_hidden(cx: &mut TestAppContext) {
    const WALL: &str = r"C:\wallmarks";
    let fs = FakeFs::new();
    let bytes = png_bytes(400, 300);
    let photo = |name: &str, attributes| {
        Entry::new(name, EntryKind::File, bytes.len() as u64, None, attributes)
    };
    fs.insert_dir(
        WALL,
        vec![
            photo("hidden.png", REPARSE | HIDDEN),
            photo("plain.png", REPARSE),
        ],
    );
    for name in ["hidden.png", "plain.png"] {
        fs.set_content(Path::new(WALL).join(name), bytes.clone());
    }
    let shell = Arc::new(FakeShell::default());
    *shell.cloud.lock() = crate::shell::CloudScan {
        sync_root: true,
        ..Default::default()
    };
    let (view, cx) = setup(cx, fs, shell, WALL);
    wait_until(cx, &view, "load", loaded(WALL));
    change_settings(cx, |s| s.show_hidden = true);
    wait_until(cx, &view, "both", |v| view_names(v).len() == 2);
    wait_until(cx, &view, "the sync root", |v| v.in_cloud(Path::new(WALL)));
    show(&view, cx, ViewMode::Photos);
    let deadline = Instant::now() + Duration::from_secs(12);
    let marks = loop {
        let marks = frame(cx);
        if cx.debug_bounds("photo-0-picture").is_some()
            && cx.debug_bounds("photo-1-picture").is_some()
        {
            break marks;
        }
        assert!(Instant::now() < deadline, "the pictures");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        with_mark(marks.clone(), "cloud: Local"),
        ["hidden.png", "plain.png"]
    );
    assert_eq!(with_mark(marks, "faded picture"), ["hidden.png"]);
    let tile = cx.debug_bounds("photo-1").expect("drawn");
    let corner = cx.debug_bounds("corner-marks-1").expect("drawn");
    assert!(tile.contains(&corner.center()), "{corner:?} in {tile:?}");
}

/// While names starting with a dot count as hidden, one shown all the same ("Show hidden items")
/// is dimmed as an item with the hidden attribute is. Told by the item's own name: a row of an
/// expanded folder is named by its path, and what is in a dot folder isn't hidden itself.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_dot_name_is_dimmed_while_it_counts_as_hidden(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\dots",
        vec![dir(".config"), dir("sub"), file("a.txt", 1)],
    );
    fs.insert_dir(r"C:\dots\.config", vec![file("inside.txt", 1)]);
    fs.insert_dir(r"C:\dots\sub", vec![file(".env", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\dots");
    wait_until(cx, &view, "load", loaded(r"C:\dots"));
    change_settings(cx, |s| {
        s.show_hidden = true;
        s.hide_dotfiles = true;
        s.details_tree = true;
    });
    wait_until(cx, &view, "the three", |v| view_names(v).len() == 3);
    cx.simulate_keystrokes("home right");
    wait_until(cx, &view, ".config expanded", |v| view_names(v).len() == 4);
    cx.simulate_keystrokes("down down right");
    wait_until(cx, &view, "sub expanded", |v| view_names(v).len() == 5);
    assert_eq!(with_mark(frame(cx), "dimmed"), [".config", ".env"]);

    change_settings(cx, |s| s.hide_dotfiles = false);
    wait_until(cx, &view, "listed again", loaded(r"C:\dots"));
    assert!(with_mark(frame(cx), "dimmed").is_empty());
}

/// What a fresh frame marks of each name as what the search looked for.
fn found(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, marks) in frame(cx) {
        for mark in marks {
            if let Some(found) = mark.strip_prefix("found: ") {
                out.push((name.clone(), found.to_owned()));
            }
        }
    }
    out
}

fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter()
        .map(|(name, mark)| ((*name).to_owned(), (*mark).to_owned()))
        .collect()
}

/// #1133, #1331: every view marks the words searched for in the names that have them, in this
/// folder and in search results. A similar name has none of them as typed, and nothing marked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_words_searched_for_are_marked_in_every_view(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\words",
        vec![
            dir("reports"),
            file("Quarterly Report.txt", 1),
            file("r_e_p_o_r_t.txt", 1),
            file("reporting.docx", 1),
        ],
    );
    fs.insert_dir(r"C:\words\reports", Vec::new());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\words");
    wait_until(cx, &view, "load", loaded(r"C:\words"));
    assert!(found(cx).is_empty(), "nothing is searched for");
    let want = pairs(&[
        ("Quarterly Report.txt", "Report"),
        ("reporting.docx", "report"),
        ("reports", "report"),
    ]);
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("report");
    for mode in [
        ViewMode::Details,
        ViewMode::Columns,
        ViewMode::Icons,
        ViewMode::List,
        ViewMode::Photos,
    ] {
        show(&view, cx, mode);
        // The first frames lay the view out for its size.
        frame(cx);
        assert_eq!(found(cx), want, "{mode:?}");
    }
    show(&view, cx, ViewMode::Details);
    view.update(cx, Explorer::toggle_similar);
    assert_eq!(with_mark(frame(cx), "name: r_e_p_o_r_t.txt").len(), 1);
    assert_eq!(found(cx), want, "with the similar one listed");

    cx.dispatch_action(FocusSearch);
    wait_until(cx, &view, "the hits", |v| final_hits(v).len() == 3);
    assert_eq!(found(cx), want, "search results");
}

/// Marked is what the name shows of the words: nothing of a hidden extension, the characters a
/// word spells in pinyin, each of several words; a word left out (`!`) or a condition marks
/// nothing.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn only_what_is_shown_of_the_words_is_marked(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\shown",
        vec![
            file("annual report.txt", 1),
            file("résumé résumé.txt", 1),
            file("报告 2026.docx", 1),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\shown");
    wait_until(cx, &view, "load", loaded(r"C:\shown"));
    change_settings(cx, |s| s.show_extensions = false);
    for (query, want) in [
        ("report.txt", pairs(&[("annual report.txt", "report")])),
        ("docx", Vec::new()),
        ("bg 26", pairs(&[("报告 2026.docx", "报告|26")])),
        ("resume", pairs(&[("résumé résumé.txt", "résumé|résumé")])),
        ("^annual !docx", pairs(&[("annual report.txt", "annual")])),
        ("ext:txt rep", pairs(&[("annual report.txt", "rep")])),
    ] {
        cx.dispatch_action(FocusFilter);
        cx.simulate_input(query);
        assert_eq!(view.update(cx, |v, _| view_names(v).len()), 1, "{query}");
        assert_eq!(found(cx), want, "{query}");
        cx.simulate_keystrokes("escape");
    }
}
