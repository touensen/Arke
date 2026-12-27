// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the name conflict dialog of copies and moves (`explorer/conflicts.rs`,
//! `explorer/conflict_dialog.rs`). The fake shell stands in for the copy engine and records what
//! it was handed; the engine's own part (nothing asks, a late name is refused) is tested in
//! `windows/fileops.rs`.

use super::*;
use crate::explorer::Choice;
use crate::op_center::OpCenter;
use crate::shell::{Landing, Placed, Seen, SettledOp};

/// A file modified at `at` (seconds into 1970), as a real listing has it.
fn dated(name: &str, size: u64, at: u64) -> Entry {
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
    Entry::new(name, EntryKind::File, size, Some(modified), 0)
}

fn settled(shell: &FakeShell) -> Vec<SettledOp> {
    shell.settled.lock().clone()
}

fn rows(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<(String, bool, Choice)> {
    view.update(cx, |v, _| v.conflict_rows())
        .unwrap_or_default()
}

fn asking(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    view.update(cx, |v, _| v.conflict_rows().is_some())
}

fn placed(source: &str, folder: &str, landing: Landing) -> Placed {
    Placed {
        source: PathBuf::from(source),
        folder: PathBuf::from(folder),
        landing,
    }
}

/// `C:\src` with a file that is free in `C:\dst`, one that meets a file, a folder that merges (a
/// file two levels down meets one, another is free) and a file that meets a folder.
fn two_folders() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\src",
        vec![
            dated("a.txt", 5, 2_000),
            dated("b.txt", 1, 1_000),
            Entry::new("Docs", EntryKind::Dir, 0, None, 0),
            dated("Report", 3, 1_000),
        ],
    );
    fs.insert_dir(
        r"C:\src\Docs",
        vec![
            dated("new.txt", 1, 1_000),
            Entry::new("sub", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(r"C:\src\Docs\sub", vec![dated("deep.txt", 9, 3_000)]);
    fs.insert_dir(
        r"C:\dst",
        vec![
            dated("a.txt", 4, 1_000),
            Entry::new("docs", EntryKind::Dir, 0, None, 0),
            Entry::new("Report", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\dst\docs",
        vec![Entry::new("Sub", EntryKind::Dir, 0, None, 0)],
    );
    fs.insert_dir(r"C:\dst\docs\Sub", vec![dated("deep.txt", 8, 1_000)]);
    fs
}

fn everything() -> Vec<PathBuf> {
    [
        r"C:\src\a.txt",
        r"C:\src\b.txt",
        r"C:\src\Docs",
        r"C:\src\Report",
    ]
    .map(PathBuf::from)
    .to_vec()
}

/// A copy whose names are taken asks once, listing every item in conflict, the ones inside a
/// folder that merges by their path, and runs nothing until the answer: its row in the operation
/// center says it waits. A file against a folder offers no Replace. Each row's own choice, set
/// with the keys, reaches the engine as that item's landing: Replace on the file as listed, Keep
/// both under a free name, Skip left out; inside the merged folder each item goes into the folder
/// it merges with. Windows is never handed a copy it could ask about.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn each_rows_choice_reaches_the_engine(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    assert_eq!(
        rows(&view, cx),
        [
            ("a.txt".to_owned(), true, Choice::KeepBoth),
            (r"Docs\sub\deep.txt".to_owned(), true, Choice::KeepBoth),
            ("Report".to_owned(), false, Choice::KeepBoth),
        ]
    );
    let (_, body, cursor) = view.update(cx, |v, _| v.conflict_text()).unwrap();
    assert!(body.contains(&*t!("conflict.merged")), "{body}");
    assert_eq!(cursor, 0);
    assert!(settled(&shell).is_empty(), "nothing runs before the answer");
    let detail = cx.update(|_, cx| OpCenter::jobs(cx).last().unwrap().detail());
    assert_eq!(detail, t!("ops.state_asking"));

    // a.txt: Replace (Right from Keep both). The deep file: Skip, then Keep both again with
    // Left. Report: Replace isn't offered, so "2" leaves it, and Skip takes.
    cx.simulate_keystrokes("right down 3 left down 2");
    assert_eq!(
        rows(&view, cx),
        [
            ("a.txt".to_owned(), true, Choice::Replace),
            (r"Docs\sub\deep.txt".to_owned(), true, Choice::Replace),
            ("Report".to_owned(), false, Choice::KeepBoth),
        ],
        "Left from Skip is Replace; Report has no Replace"
    );
    cx.simulate_keystrokes("3 up 1 enter");
    wait_until(cx, &view, "runs", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    let [op] = settled(&shell).try_into().unwrap();
    assert_eq!(
        op.items,
        [
            placed(r"C:\src\a.txt", r"C:\dst", Landing::Replaces),
            placed(r"C:\src\b.txt", r"C:\dst", Landing::Free),
            placed(r"C:\src\Docs\new.txt", r"C:\dst\docs", Landing::Free),
            placed(
                r"C:\src\Docs\sub\deep.txt",
                r"C:\dst\docs\Sub",
                Landing::Renamed("deep (2).txt".into())
            ),
        ]
    );
    assert_eq!(
        op.replaced,
        [Seen {
            path: PathBuf::from(r"C:\dst\a.txt"),
            size: 4,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000)),
        }],
        "only the file the user saw, as they saw it"
    );
    assert_eq!(
        op.op,
        FileOp::Copy {
            sources: everything()[..3].to_vec(),
            dest: PathBuf::from(r"C:\dst"),
        },
        "Report was skipped"
    );
    assert!(shell.unsettled.lock().is_empty());
}

/// The buttons above the list set every row (Replace only where it is offered), and so do
/// Ctrl+1, 2, 3; Esc then cancels and nothing runs. A paste asks the same way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn apply_to_all_and_escape_runs_nothing(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: everything(),
            cut: true,
        },
        1,
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\dst");
    wait_until(cx, &view, "load", loaded(r"C:\dst"));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    let choices = |view: &Entity<Explorer>, cx: &mut VisualTestContext| -> Vec<Choice> {
        rows(view, cx).into_iter().map(|(_, _, c)| c).collect()
    };
    let replace_all = cx
        .debug_bounds("conflict-all-replace")
        .expect("Replace all is drawn");
    cx.simulate_click(replace_all.center(), gpui::Modifiers::none());
    assert_eq!(
        choices(&view, cx),
        [Choice::Replace, Choice::Replace, Choice::KeepBoth]
    );
    cx.simulate_keystrokes("ctrl-3");
    assert_eq!(choices(&view, cx), [Choice::Skip; 3]);
    cx.simulate_keystrokes("ctrl-1");
    assert_eq!(choices(&view, cx), [Choice::KeepBoth; 3]);

    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    assert!(settled(&shell).is_empty(), "Esc runs nothing");
    assert!(shell.ops().is_empty());
    assert!(shell.unsettled.lock().is_empty());
}

/// A copy into the item's own folder keeps both without asking (the system names the copy); a
/// move into its own folder does nothing. Neither asks.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn own_folder_copies_keep_both_and_moves_do_nothing(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    let a = PathBuf::from(r"C:\src\a.txt");
    view.update(cx, |v, cx| {
        v.run_transfer(vec![a.clone()], PathBuf::from(r"C:\src"), false, cx);
    });
    wait_until(cx, &view, "copied", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    let [op] = settled(&shell).try_into().unwrap();
    assert_eq!(
        op.items,
        [placed(r"C:\src\a.txt", r"C:\src", Landing::Duplicate)]
    );
    view.update(cx, |v, cx| {
        v.run_transfer(vec![a], PathBuf::from(r"C:\SRC"), true, cx);
    });
    wait_until(cx, &view, "moved", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    assert_eq!(settled(&shell).len(), 1, "nothing to run");
    assert!(shell.unsettled.lock().is_empty());
}

/// Thousands of conflicts open at once and stay smooth: only the rows in view are drawn, End
/// reaches the last one, and every one gets a name of its own.
#[gpui::test]
fn thousands_of_conflicts_draw_only_what_is_in_view(cx: &mut TestAppContext) {
    const COUNT: usize = 3_000;
    let fs = FakeFs::new();
    let names: Vec<String> = (0..COUNT).map(|i| format!("f{i:04}.txt")).collect();
    fs.insert_dir(
        r"C:\many",
        names.iter().map(|n| dated(n, 1, 1_000)).collect::<Vec<_>>(),
    );
    fs.insert_dir(
        r"C:\to",
        names.iter().map(|n| dated(n, 2, 2_000)).collect::<Vec<_>>(),
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\many");
    wait_until(cx, &view, "load", loaded(r"C:\many"));
    let sources: Vec<PathBuf> = names
        .iter()
        .map(|n| PathBuf::from(r"C:\many").join(n))
        .collect();
    view.update(cx, |v, cx| {
        v.run_transfer(sources, PathBuf::from(r"C:\to"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    cx.run_until_parked();
    assert_eq!(rows(&view, cx).len(), COUNT);
    assert!(cx.debug_bounds("conflict-row-0").is_some());
    assert!(
        cx.debug_bounds("conflict-row-2999").is_none(),
        "rows out of view aren't drawn"
    );
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("conflict-row-2999").is_some(),
        "End shows the last"
    );
    assert!(cx.debug_bounds("conflict-row-0").is_none());
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "runs", |v| v.running.count() == 0);
    let [op] = settled(&shell).try_into().unwrap();
    let kept: std::collections::HashSet<String> = op
        .items
        .iter()
        .filter_map(|p| p.new_name().map(str::to_lowercase))
        .collect();
    assert_eq!(kept.len(), COUNT);
}

/// A move that merges folders asks about what meets inside them too, then empties them: the
/// folders it moves the items out of are listed to be removed, deepest first.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merging_move_asks_inside_and_empties_its_folders(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    view.update(cx, |v, cx| {
        v.run_transfer(
            vec![PathBuf::from(r"C:\src\Docs")],
            PathBuf::from(r"C:\dst"),
            true,
            cx,
        );
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    assert_eq!(
        rows(&view, cx),
        [(r"Docs\sub\deep.txt".to_owned(), true, Choice::KeepBoth)]
    );
    cx.simulate_keystrokes("2 enter");
    wait_until(cx, &view, "runs", |v| v.running.count() == 0);
    let [op] = settled(&shell).try_into().unwrap();
    assert!(op.is_move());
    assert_eq!(
        op.emptied,
        [
            PathBuf::from(r"C:\src\Docs\sub"),
            PathBuf::from(r"C:\src\Docs")
        ]
    );
    assert_eq!(
        op.items,
        [
            placed(r"C:\src\Docs\new.txt", r"C:\dst\docs", Landing::Free),
            placed(
                r"C:\src\Docs\sub\deep.txt",
                r"C:\dst\docs\Sub",
                Landing::Replaces
            ),
        ]
    );
}

/// Cancel in the operation center while the dialog is open closes it, and nothing runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cancelling_the_job_closes_its_question(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    let progress = cx.update(|_, cx| Arc::clone(&OpCenter::jobs(cx).last().unwrap().progress));
    progress.cancel.store(true, Ordering::Relaxed);
    wait_until(cx, &view, "closed", |v| {
        v.conflict_rows().is_none() && v.running.count() == 0
    });
    assert!(settled(&shell).is_empty());
}

/// A folder pasted onto a copy of itself with 1,500 files, half of them there already (#642):
/// one question lists every taken name, "Replace all" covers every one of them, and the paste
/// runs with each item landing as chosen and its job finishing. Pasted again, Skip all leaves
/// only the free ones. Nothing waits past the test's time.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_large_conflicting_paste_asks_once_and_applies_to_all(cx: &mut TestAppContext) {
    const FILES: usize = 1_500;
    const TAKEN: usize = 750;
    let fs = FakeFs::new();
    let names: Vec<String> = (0..FILES).map(|i| format!("IMG_{i:04}.jpg")).collect();
    let pics = || Entry::new("Pics", EntryKind::Dir, 0, None, 0);
    fs.insert_dir(r"C:\src", vec![pics()]);
    fs.insert_dir(
        r"C:\src\Pics",
        names.iter().map(|n| dated(n, 2, 2_000)).collect::<Vec<_>>(),
    );
    fs.insert_dir(r"C:\dst", vec![pics()]);
    fs.insert_dir(
        r"C:\dst\Pics",
        names[..TAKEN]
            .iter()
            .map(|n| dated(n, 1, 1_000))
            .collect::<Vec<_>>(),
    );
    let shell = Arc::new(FakeShell::default());
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\src\Pics")],
            cut: false,
        },
        1,
    ));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\dst");
    wait_until(cx, &view, "load", loaded(r"C:\dst"));
    let choices = |view: &Entity<Explorer>, cx: &mut VisualTestContext| -> Vec<Choice> {
        rows(view, cx).into_iter().map(|(_, _, c)| c).collect()
    };

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    let asked = rows(&view, cx);
    assert_eq!(asked.len(), TAKEN, "every taken name, in one question");
    assert_eq!(asked[0].0, r"Pics\IMG_0000.jpg");
    assert!(asked.iter().all(|(_, replaceable, _)| *replaceable));
    let replace_all = cx
        .debug_bounds("conflict-all-replace")
        .expect("Replace all is drawn");
    cx.simulate_click(replace_all.center(), gpui::Modifiers::none());
    assert_eq!(choices(&view, cx), [Choice::Replace; TAKEN]);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "pasted", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    let [op] = settled(&shell).try_into().unwrap();
    assert_eq!(op.items.len(), FILES);
    assert!(
        op.items
            .iter()
            .all(|p| p.folder == Path::new(r"C:\dst\Pics")),
        "each file goes into the folder it merges with"
    );
    let replacing = op
        .items
        .iter()
        .filter(|p| p.landing == Landing::Replaces)
        .count();
    assert_eq!(replacing, TAKEN);
    assert_eq!(op.replaced.len(), TAKEN, "every file the user saw");
    assert!(
        finished_jobs(cx).last().is_some_and(|(_, done)| *done),
        "the paste's job finished"
    );

    // Again, with Skip for all: only the free half goes.
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "asks again", |v| v.conflict_rows().is_some());
    cx.simulate_keystrokes("ctrl-3");
    assert_eq!(choices(&view, cx), [Choice::Skip; TAKEN]);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "pasted again", |v| v.running.count() == 0);
    let ops = settled(&shell);
    let skipped = ops.last().unwrap();
    assert_eq!(skipped.items.len(), FILES - TAKEN);
    assert!(skipped.items.iter().all(|p| p.landing == Landing::Free));
    assert!(skipped.replaced.is_empty());
    assert!(shell.unsettled.lock().is_empty(), "Windows is never asked");
}

/// A question that comes while its tab is in the background brings the tab forward: the
/// question is drawn over the pane that asks, and the job would otherwise wait unseen (#642).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_question_from_a_tab_in_the_background_brings_it_forward(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\src"));
    ws.update_in(cx, |ws, window, cx| {
        let at = ws.tab_views().count();
        ws.open_tab(PathBuf::from(r"C:\dst"), at, true, window, cx);
    });
    let second = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &second, "load", loaded(r"C:\dst"));
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);

    first.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &first, "asks", |v| v.conflict_rows().is_some());
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        0,
        "the tab that asks comes forward"
    );
    cx.simulate_keystrokes("escape");
    wait_until(cx, &first, "cancelled", |v| {
        v.conflict_rows().is_none() && v.running.count() == 0
    });
    assert!(settled(&shell).is_empty());
}

/// What a screen reader reads as focused, as (role, label).
fn reads(cx: &mut VisualTestContext) -> (String, String) {
    let screen = super::screen::Screen::read(cx);
    let on = screen.focused().expect("something has the focus");
    (on.role().to_owned(), on.label().to_owned())
}

/// Presses Tab until the keyboard is on the `role` named `name` (the first one Tab reaches).
fn tab_to(cx: &mut VisualTestContext, role: &str, name: &str) {
    for _ in 0..20 {
        if reads(cx) == (role.to_owned(), name.to_owned()) {
            return;
        }
        cx.simulate_keystrokes("tab");
    }
    panic!("Tab never reached the {role} {name:?}");
}

/// Every choice in the dialog is read out, the same one again too (a new line each time, which a
/// screen reader always reads), and after one for all also what starts it, with the keyboard on
/// it. "Replace all" and Enter then replace everything that can be.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_screen_reader_hears_every_choice(cx: &mut TestAppContext) {
    // The status line in the dialog: its text and which node it is.
    fn said(cx: &mut VisualTestContext) -> Option<(String, accesskit::NodeId)> {
        let screen = super::screen::Screen::read(cx);
        screen
            .with_role("Dialog")
            .flat_map(|dialog| dialog.descendants())
            .find(|n| n.role() == "Status")
            .map(|n| (n.label().to_owned(), n.id()))
    }
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    assert_eq!(said(cx), None, "nothing chosen yet");
    let all = |count: &str, choice: &str| {
        t!(
            "conflict.said_all",
            count = count,
            choice = choice,
            go = t!("conflict.go")
        )
        .into_owned()
    };
    let replaced = all("2 / 3", &t!("conflict.replace"));

    tab_to(cx, "Button", &t!("conflict.all_replace"));
    cx.simulate_keystrokes("enter");
    let first = said(cx).expect("a choice is read out");
    assert_eq!(first.0, replaced, "a file against a folder isn't counted");
    let go = ("Button".to_owned(), t!("conflict.go").into_owned());
    assert_eq!(reads(cx), go, "the next Enter starts it");
    tab_to(cx, "Button", &t!("conflict.all_replace"));
    space(cx);
    let second = said(cx).unwrap();
    assert_eq!(second.0, replaced);
    assert_ne!(first.1, second.1, "the same choice again is a new line");
    assert_eq!(reads(cx), go);
    cx.simulate_keystrokes("ctrl-3");
    assert_eq!(said(cx).unwrap().0, all("3", &t!("conflict.skip")));

    // One row: the keys' row, then one that can't be replaced, which says what it keeps.
    cx.simulate_keystrokes("home 1");
    let name = rows(&view, cx)[0].0.clone();
    let one = |name: &str, choice: &str| crate::a11y::item_label(name, &[choice]);
    assert_eq!(said(cx).unwrap().0, one(&name, &t!("conflict.keep_both")));
    cx.simulate_keystrokes("right");
    assert_eq!(said(cx).unwrap().0, one(&name, &t!("conflict.replace")));
    cx.simulate_keystrokes("end 2");
    let last = rows(&view, cx)[2].0.clone();
    assert_eq!(said(cx).unwrap().0, one(&last, &t!("conflict.skip")));

    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks again", |v| v.conflict_rows().is_some());
    tab_to(cx, "Button", &t!("conflict.all_replace"));
    cx.simulate_keystrokes("enter");
    assert_eq!(said(cx).unwrap().0, replaced);
    assert!(asking(&view, cx), "only another Enter starts it");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "runs", |v| v.running.count() == 0);
    let ran = settled(&shell);
    assert_eq!(ran.len(), 1);
    let written_over = ran[0]
        .items
        .iter()
        .filter(|item| item.landing == Landing::Replaces);
    assert_eq!(written_over.count(), 2);
}

/// Ctrl+L with the name conflict dialog open puts the keyboard in the path bar behind its veil,
/// where typing a path would navigate the pane under the dialog: the dialog owns the keyboard.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn ctrl_l_does_nothing_behind_the_conflict_dialog(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    assert!(!super::path_bar::editing_path(cx));
    cx.simulate_keystrokes("ctrl-l");
    assert!(
        !super::path_bar::editing_path(cx),
        "the path bar behind the dialog took the keyboard"
    );
    assert!(asking(&view, cx));
}

/// What a command of the pane could change, to see that none did.
fn pane_state(
    view: &Entity<Explorer>,
    shell: &FakeShell,
    cx: &mut VisualTestContext,
) -> (
    bool,
    crate::explorer::ViewMode,
    Option<PathBuf>,
    String,
    usize,
) {
    let editing = super::path_bar::editing_path(cx);
    let (mode, path, query) = view.update(cx, |v, _| {
        (
            v.view_mode,
            v.current_path().map(Path::to_path_buf),
            v.query.clone(),
        )
    });
    (editing, mode, path, query, shell.ops().len())
}

/// The keys of the pane's commands: where to type, back and forward, refresh, the views, hidden
/// items, rename, delete, cut, copy, paste, undo and redo, new folder, the other side.
const PANE_KEYS: &str = "ctrl-l alt-d ctrl-f ctrl-shift-f ctrl-k f5 alt-left alt-right alt-up \
    ctrl-h ctrl-shift-6 ctrl-shift-2 ctrl-shift-5 ctrl-shift-9 delete ctrl-x ctrl-c ctrl-v ctrl-z \
    ctrl-y ctrl-shift-n ctrl-shift-c ctrl-shift-a alt-c alt-m";

/// While a dialog of the pane is open over it, none of the pane's commands does anything: the
/// name conflict dialog and the confirmation (a permanent delete) alike.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_panes_commands_do_nothing_behind_its_dialogs(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));

    // The confirmation.
    cx.simulate_keystrokes("down shift-delete");
    assert!(view.update(cx, |v, _| v.confirm_title().is_some()));
    let before = pane_state(&view, &shell, cx);
    for key in PANE_KEYS.split_whitespace() {
        cx.simulate_keystrokes(key);
        assert_eq!(
            pane_state(&view, &shell, cx),
            before,
            "{key} did something behind the confirmation"
        );
        assert!(view.update(cx, |v, _| v.confirm_title().is_some()), "{key}");
    }
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.confirm_title().is_some()));

    // The name conflicts.
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    let before = pane_state(&view, &shell, cx);
    for key in PANE_KEYS.split_whitespace() {
        cx.simulate_keystrokes(key);
        assert_eq!(
            pane_state(&view, &shell, cx),
            before,
            "{key} did something behind the conflict dialog"
        );
        assert!(asking(&view, cx), "{key}");
    }
}

/// Space down and up.
fn space(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("space");
    super::dialog_keys::release(cx, "space");
}

/// The dialog from the keyboard, as a screen reader user has it (#795): it opens with the
/// keyboard on Continue; Tab and Shift+Tab go round every button, each row's choices included
/// (only the ones the row allows), and stay in the dialog; Enter and Space press the button with
/// the keyboard as a click does. Up and Down take the keyboard back to the list's rows.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_button_of_the_conflict_dialog_works_from_the_keyboard(cx: &mut TestAppContext) {
    let fs = two_folders();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\src");
    wait_until(cx, &view, "load", loaded(r"C:\src"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    super::screen::connect(cx);
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    let button = |name: &str| ("Button".to_owned(), name.to_owned());
    let radio = |name: &str| ("RadioButton".to_owned(), name.to_owned());
    let go = button(&t!("conflict.go"));
    let cancel = button(&t!("confirm.cancel"));
    assert_eq!(reads(cx), go, "the keyboard starts on Continue");

    // Round once: every button, then back on Continue.
    let mut stops = Vec::new();
    for _ in 0..20 {
        cx.simulate_keystrokes("tab");
        let on = reads(cx);
        if on == go {
            break;
        }
        stops.push(on);
    }
    let (keep, replace, skip) = (
        t!("conflict.keep_both").into_owned(),
        t!("conflict.replace").into_owned(),
        t!("conflict.skip").into_owned(),
    );
    assert_eq!(
        stops,
        [
            button(&t!("conflict.all_keep_both")),
            button(&t!("conflict.all_replace")),
            button(&t!("conflict.all_skip")),
            radio(&keep),
            radio(&replace),
            radio(&skip),
            radio(&keep),
            radio(&replace),
            radio(&skip),
            // Report, a file against a folder: no Replace.
            radio(&keep),
            radio(&skip),
            cancel.clone(),
        ]
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(reads(cx), cancel, "Shift+Tab goes back");
    cx.simulate_keystrokes("tab");
    assert_eq!(reads(cx), go);

    let choices = |cx: &mut VisualTestContext| -> Vec<Choice> {
        rows(&view, cx).into_iter().map(|(_, _, c)| c).collect()
    };
    // Enter and Space on the buttons above the list.
    tab_to(cx, "Button", &t!("conflict.all_replace"));
    cx.simulate_keystrokes("enter");
    assert_eq!(
        choices(cx),
        [Choice::Replace, Choice::Replace, Choice::KeepBoth]
    );
    assert!(asking(&view, cx), "Enter on a button doesn't run Continue");
    tab_to(cx, "Button", &t!("conflict.all_skip"));
    space(cx);
    assert_eq!(choices(cx), [Choice::Skip; 3]);

    // A row's choices: the first row's Keep both, then its Replace.
    tab_to(cx, "RadioButton", &keep);
    cx.simulate_keystrokes("enter");
    assert_eq!(choices(cx)[0], Choice::KeepBoth);
    cx.simulate_keystrokes("tab");
    assert_eq!(reads(cx), radio(&replace));
    space(cx);
    assert_eq!(
        choices(cx),
        [Choice::Replace, Choice::Skip, Choice::Skip],
        "Space presses the row's choice, and only that row's"
    );

    // Down takes the keyboard to the list: the row it reaches is read.
    cx.simulate_keystrokes("down");
    let (role, name) = reads(cx);
    assert_eq!(role, "ListBoxOption");
    assert!(name.starts_with(r"Docs\sub\deep.txt"), "{name}");

    // Space on Cancel cancels; nothing runs.
    tab_to(cx, "Button", &t!("confirm.cancel"));
    space(cx);
    wait_until(cx, &view, "cancelled", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    assert!(settled(&shell).is_empty());

    // Asked again: Space on Continue (where the keyboard starts) goes on.
    view.update(cx, |v, cx| {
        v.run_transfer(everything(), PathBuf::from(r"C:\dst"), false, cx);
    });
    wait_until(cx, &view, "asks again", |v| v.conflict_rows().is_some());
    assert_eq!(reads(cx), go);
    space(cx);
    wait_until(cx, &view, "runs", |v| v.running.count() == 0);
    assert!(!asking(&view, cx));
    assert_eq!(settled(&shell).len(), 1);
}
