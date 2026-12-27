// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: drops on a shortcut, which is the folder it leads to (#1786).

use super::*;

use crate::explorer::drop_policy::Label;
use gpui::{Modifiers, MouseButton, Pixels, Point, point, px};

/// A pane on `C:\d`, which holds the shortcut `go.lnk` (the first row), leading to `target` (a
/// folder if `is_dir`), and the file `x.txt`. There are also the folder `C:\target` and the file
/// `C:\tools\tool.exe`.
fn with_shortcut<'a>(
    cx: &'a mut TestAppContext,
    target: &str,
    is_dir: bool,
) -> (Arc<FakeShell>, Entity<Explorer>, &'a mut VisualTestContext) {
    let entries = vec![file("go.lnk", 1), file("x.txt", 1)];
    let (shell, _fs, view, cx) = with_files(cx, entries, target);
    shell.shortcuts.lock()[0].2 = is_dir;
    (shell, view, cx)
}

/// [`with_shortcut`] to a folder, with `entries` in `C:\d`, and its file system.
fn with_files<'a>(
    cx: &'a mut TestAppContext,
    entries: Vec<Entry>,
    target: &str,
) -> (
    Arc<FakeShell>,
    Arc<FakeFs>,
    Entity<Explorer>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", entries);
    fs.insert_dir(r"C:\target", vec![]);
    fs.insert_dir(r"C:\tools", vec![file("tool.exe", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell
        .shortcuts
        .lock()
        .push((PathBuf::from(r"C:\d\go.lnk"), PathBuf::from(target), true));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\d");
    wait_until(cx, &view, "load", loaded(r"C:\d"));
    cx.run_until_parked();
    (shell, fs, view, cx)
}

/// The middle of what is drawn as `selector`.
fn middle(cx: &mut VisualTestContext, selector: &'static str) -> Point<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
        .center()
}

/// Presses on `from`, picks up what is there and rests over `to` with `keys` held. Returns where
/// the pointer is.
fn drag_over(
    cx: &mut VisualTestContext,
    from: Point<Pixels>,
    to: Point<Pixels>,
    keys: Modifiers,
) -> Point<Pixels> {
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(30.), px(4.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, MouseButton::Left, keys);
    let over = to + point(px(1.), px(0.));
    cx.simulate_mouse_move(over, MouseButton::Left, keys);
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the drag started");
    over
}

/// Drags `x.txt` over the shortcut.
fn drag_x_over_shortcut(cx: &mut VisualTestContext, keys: Modifiers) -> Point<Pixels> {
    // On its name: the row's blank space would draw a marquee (#917).
    let (x, link) = (middle(cx, "name:x.txt"), middle(cx, "row-0"));
    drag_over(cx, x, link, keys)
}

/// A file let go on a shortcut to a folder moves into that folder, as in File Explorer; it isn't
/// opened "with" the shortcut, which only opened the folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_dropped_on_a_shortcut_to_a_folder_moves_into_it(cx: &mut TestAppContext) {
    let (shell, _view, cx) = with_shortcut(cx, r"C:\target", true);
    let over = drag_x_over_shortcut(cx, Modifiers::none());
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    wait_shell_in(cx, "what the drop does", || {
        !shell.ops().is_empty() || !shell.programs_run.lock().is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\d\x.txt")],
            dest: PathBuf::from(r"C:\target"),
        }],
        "into the folder the shortcut leads to"
    );
    assert!(shell.programs_run.lock().is_empty(), "nothing is opened");
}

/// What the drag card says where the pointer is.
fn hint(cx: &mut VisualTestContext) -> Option<Label> {
    cx.update(|window, cx| {
        crate::explorer::hovered_at(window.mouse_position(), cx).and_then(|p| p.decision.label)
    })
}

/// The folder the drag card names where the pointer is.
fn named(cx: &mut VisualTestContext) -> Option<PathBuf> {
    cx.update(|window, cx| {
        crate::explorer::hovered_at(window.mouse_position(), cx).and_then(|p| p.dest.clone())
    })
}

/// Waits, with the pointer at rest, until the drag card says `label`.
fn wait_hint(cx: &mut VisualTestContext, label: Label) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let shown = hint(cx);
        if shown == Some(label) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{label:?} should show, not {shown:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Makes reading shortcuts wait until what is returned is dropped.
fn hold_shortcuts(shell: &FakeShell) -> flume::Sender<()> {
    let (release, gate) = flume::bounded(1);
    *shell.shortcut_gate.lock() = Some(gate);
    release
}

/// Asserts that nothing was done with the dropped files.
fn nothing_done(shell: &FakeShell) {
    assert!(shell.ops().is_empty(), "{:?}", shell.ops());
    assert!(shell.programs_run.lock().is_empty(), "nothing is opened");
    assert!(shell.shortcuts_made.lock().is_empty(), "no shortcuts");
}

/// The card names the folder the shortcut leads to, as File Explorer's hint does, also while the
/// pointer rests; the keys count as on that folder: with Ctrl the file is copied into it. The
/// shortcut isn't read before a drag is over it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_card_names_the_folder_and_ctrl_copies_into_it(cx: &mut TestAppContext) {
    let (shell, _view, cx) = with_shortcut(cx, r"C:\target", true);
    let x = middle(cx, "name:x.txt");
    assert!(shell.shortcuts_read.lock().is_empty(), "no drag, not read");
    drag_x_over_shortcut(cx, Modifiers::none());
    wait_hint(cx, Label::Move);
    assert_eq!(named(cx), Some(PathBuf::from(r"C:\target")));

    let over = middle(cx, "row-0");
    cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::control());
    assert_eq!(hint(cx), Some(Label::Copy));
    cx.simulate_mouse_move(x, MouseButton::Left, Modifiers::control());
    cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::control());
    cx.run_until_parked();
    assert_eq!(hint(cx), Some(Label::Copy));
    assert_eq!(shell.shortcuts_read.lock().len(), 1, "once per drag");
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::control());
    wait_shell_in(cx, "the copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\d\x.txt")],
            dest: PathBuf::from(r"C:\target"),
        }]
    );
}

/// A folder on a share is another volume: no key copies.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_to_a_folder_on_a_share_copies(cx: &mut TestAppContext) {
    const IN: &str = r"\\nas\share\in";
    let (shell, fs, _view, cx) = with_files(cx, vec![file("go.lnk", 1), file("x.txt", 1)], IN);
    fs.insert_dir(IN, vec![]);
    let over = drag_x_over_shortcut(cx, Modifiers::none());
    wait_hint(cx, Label::Copy);
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    wait_shell_in(cx, "the copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\d\x.txt")],
            dest: PathBuf::from(IN),
        }]
    );
}

/// Until the shortcut is read the card promises nothing it may not keep, and a drop waits for the
/// answer: it goes into the folder with the keys it was let go with.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_before_the_shortcut_is_read_waits_for_it(cx: &mut TestAppContext) {
    let (shell, _view, cx) = with_shortcut(cx, r"C:\target", true);
    let release = hold_shortcuts(&shell);
    let over = drag_x_over_shortcut(cx, Modifiers::none());
    assert_eq!(hint(cx), Some(Label::ReadingShortcut));
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::control());
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()), "let go");
    nothing_done(&shell);
    // The keys now are another matter.
    cx.simulate_modifiers_change(Modifiers::shift());
    drop(release);
    wait_shell_in(cx, "the copy", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\d\x.txt")],
            dest: PathBuf::from(r"C:\target"),
        }],
        "Ctrl was held at the drop"
    );
    assert!(shell.programs_run.lock().is_empty(), "nothing is opened");
}

/// With Alt the drop menu asks, for the folder the shortcut leads to; also once a drop that waited
/// has its answer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_that_asks_asks_for_the_folder(cx: &mut TestAppContext) {
    let (shell, view, cx) = with_shortcut(cx, r"C:\target", true);
    let release = hold_shortcuts(&shell);
    let over = drag_x_over_shortcut(cx, Modifiers::alt());
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::alt());
    cx.run_until_parked();
    assert_eq!(menu_labels(&view, cx), None, "not before it is known");
    drop(release);
    wait_until(cx, &view, "the drop menu", |v| {
        v.context_menu.open.is_some()
    });
    let dest = view.update(cx, |v, _| v.pending_drop.as_ref().map(|p| p.dest.clone()));
    assert_eq!(dest, Some(Some(PathBuf::from(r"C:\target"))));
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(
        labels.first().is_some_and(|l| l.contains("target")),
        "{labels:?}"
    );
    nothing_done(&shell);
}

/// A shortcut whose folder is gone takes nothing, and the card says why.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_to_a_folder_that_is_gone_takes_nothing(cx: &mut TestAppContext) {
    let (shell, _view, cx) = with_shortcut(cx, r"C:\gone", true);
    let over = drag_x_over_shortcut(cx, Modifiers::none());
    wait_hint(cx, Label::BrokenShortcut);
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()), "let go");
    nothing_done(&shell);
}

/// Let go before that was known, the pane says it, since the card is gone.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_drop_that_waited_for_a_folder_that_is_gone_says_so(cx: &mut TestAppContext) {
    let (shell, view, cx) = with_shortcut(cx, r"C:\gone", true);
    let release = hold_shortcuts(&shell);
    let over = drag_x_over_shortcut(cx, Modifiers::none());
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    drop(release);
    wait_until(cx, &view, "the error", |v| v.error.is_some());
    view.update(cx, |v, _| {
        assert_eq!(v.error.as_deref(), Some(&*t!("error.shortcut_folder_gone")));
    });
    nothing_done(&shell);
}

/// A shortcut to a program opens the files with it, as before.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_to_a_program_opens_the_files(cx: &mut TestAppContext) {
    let (shell, _view, cx) = with_shortcut(cx, r"C:\tools\tool.exe", false);
    let over = drag_x_over_shortcut(cx, Modifiers::none());
    wait_hint(cx, Label::OpenWith);
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    wait_shell_in(cx, "the program", || !shell.programs_run.lock().is_empty());
    assert_eq!(
        *shell.programs_run.lock(),
        [(
            PathBuf::from(r"C:\d\go.lnk"),
            vec![PathBuf::from(r"C:\d\x.txt")]
        )]
    );
    assert!(shell.ops().is_empty(), "nothing moved or copied");
}

/// What the card says over a shortcut, by its target and by what the shortcut recorded of it
/// (whether it is a folder, if anything). Only one to a folder that is gone is refused: one to a
/// file is the system's to repair, and a file on a server isn't looked for at all.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_counts_by_its_target_and_its_record(cx: &mut TestAppContext) {
    let rows: [(&str, &str, Option<bool>, Label); 9] = [
        ("0.lnk", r"C:\target", Some(true), Label::Move),
        ("1.lnk", r"C:\gone", Some(true), Label::BrokenShortcut),
        ("2.lnk", r"C:\gone\tool.exe", Some(false), Label::OpenWith),
        ("3.lnk", r"C:\gone\plain", Some(false), Label::OpenWith),
        ("4.lnk", r"C:\target", None, Label::Move),
        ("5.lnk", r"C:\gone", None, Label::BrokenShortcut),
        ("6.lnk", r"C:\gone\tool.exe", None, Label::OpenWith),
        (
            "7.lnk",
            r"\\nas\share\gone",
            Some(true),
            Label::BrokenShortcut,
        ),
        (
            "8.lnk",
            r"\\nas\share\tool.exe",
            Some(false),
            Label::OpenWith,
        ),
    ];
    let mut entries: Vec<Entry> = rows.iter().map(|(name, ..)| file(name, 1)).collect();
    entries.push(file("x.txt", 1));
    let (shell, fs, _view, cx) = with_files(cx, entries, r"C:\target");
    for (name, target, recorded, _) in rows {
        let link = Path::new(r"C:\d").join(name);
        if recorded.is_none() {
            shell.shortcuts_unrecorded.lock().push(link.clone());
        }
        let folder = recorded.unwrap_or(false);
        shell
            .shortcuts
            .lock()
            .push((link, PathBuf::from(target), folder));
    }
    // One drag over all of them.
    let mut over = drag_x_over_shortcut(cx, Modifiers::none());
    for (ix, (.., label)) in rows.into_iter().enumerate() {
        let row: &'static str = format!("row-{ix}").leak();
        over = middle(cx, row);
        cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::none());
        wait_hint(cx, label);
    }
    let server = Path::new(r"\\nas\share\tool.exe");
    assert!(
        !fs.statted().iter().any(|p| p == server),
        "a file on a server isn't touched"
    );
    // The last one: handed to the system, as before.
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    wait_shell_in(cx, "the program", || !shell.programs_run.lock().is_empty());
    assert_eq!(
        *shell.programs_run.lock(),
        [(
            PathBuf::from(r"C:\d\8.lnk"),
            vec![PathBuf::from(r"C:\d\x.txt")]
        )]
    );
}

/// A shortcut picked up and let go on its own row stays there: it doesn't go into the folder it
/// leads to, and isn't even read.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_dropped_on_itself_stays(cx: &mut TestAppContext) {
    let (shell, _view, cx) = with_shortcut(cx, r"C:\target", true);
    let (name, row) = (middle(cx, "name:go.lnk"), middle(cx, "row-0"));
    let over = drag_over(cx, name, row, Modifiers::none());
    assert_eq!(hint(cx), Some(Label::NoTarget));
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(shell.shortcuts_read.lock().is_empty(), "not read");
    nothing_done(&shell);
}

/// A folder isn't dropped into itself through a shortcut, whatever case the shortcut has the
/// folder's name in.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_not_dropped_into_itself_through_a_shortcut(cx: &mut TestAppContext) {
    let entries = vec![dir("box"), file("go.lnk", 1)];
    let (shell, _fs, _view, cx) = with_files(cx, entries, r"C:\d\BOX");
    let (folder, link) = (middle(cx, "name:box"), middle(cx, "row-1"));
    let over = drag_over(cx, folder, link, Modifiers::none());
    wait_hint(cx, Label::NoTarget);
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    nothing_done(&shell);
}

/// Files from another program go into the folder too, and the cursor says what the drop does.
#[cfg(windows)]
#[gpui::test]
fn files_from_another_program_go_into_the_folder(cx: &mut TestAppContext) {
    use crate::platform::DropEffect;
    use gpui::{ExternalPaths, FileDropEvent};
    let (shell, _view, cx) = with_shortcut(cx, r"C:\target", true);
    let near = PathBuf::from(r"C:\src\near.txt");
    let link = middle(cx, "row-0");
    cx.simulate_event(FileDropEvent::Entered {
        position: link,
        paths: ExternalPaths(vec![near.clone()].into()),
    });
    cx.simulate_event(FileDropEvent::Pending { position: link });
    wait_hint(cx, Label::Move);
    assert_eq!(named(cx), Some(PathBuf::from(r"C:\target")));
    // Windows asks again while the pointer rests.
    let _ = crate::platform::sys::take_shown_drop_effect();
    cx.simulate_event(FileDropEvent::Pending { position: link });
    assert_eq!(
        crate::platform::sys::take_shown_drop_effect(),
        Some(Some(DropEffect::Move)),
        "the cursor"
    );
    cx.simulate_event(FileDropEvent::Submit { position: link });
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![near],
            dest: PathBuf::from(r"C:\target"),
        }]
    );
    assert!(shell.programs_run.lock().is_empty(), "nothing is opened");
}

/// Among search results, where programs take nothing, a shortcut to a folder takes files into it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_found_by_a_search_takes_files(cx: &mut TestAppContext) {
    let entries = vec![file("go_q.lnk", 1), file("note_q.txt", 1)];
    let (shell, _fs, view, cx) = with_files(cx, entries, r"C:\target");
    shell.shortcuts.lock()[0].0 = PathBuf::from(r"C:\d\go_q.lnk");
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("_q");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 2);
    cx.run_until_parked();
    let (note, link) = (middle(cx, "name:note_q.txt"), middle(cx, "name:go_q.lnk"));
    let over = drag_over(cx, note, link, Modifiers::none());
    wait_hint(cx, Label::Move);
    cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
    wait_shell_in(cx, "the move", || !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Move {
            sources: vec![PathBuf::from(r"C:\d\note_q.txt")],
            dest: PathBuf::from(r"C:\target"),
        }]
    );
}

/// In the column left of the current one a shortcut to a folder takes files into it, and one to a
/// file leaves them to the column's folder, as any file there does.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_in_the_parent_column_takes_files(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\m",
        vec![dir("one"), file("go.lnk", 1), file("run.lnk", 1)],
    );
    fs.insert_dir(r"C:\m\one", vec![file("x.txt", 1)]);
    fs.insert_dir(r"C:\target", vec![]);
    fs.insert_dir(r"C:\tools", vec![file("tool.exe", 1)]);
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().extend([
        (
            PathBuf::from(r"C:\m\go.lnk"),
            PathBuf::from(r"C:\target"),
            true,
        ),
        (
            PathBuf::from(r"C:\m\run.lnk"),
            PathBuf::from(r"C:\tools\tool.exe"),
            false,
        ),
    ]);
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1800.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "parent column", |v| {
        v.parent_column_names().len() == 3
    });
    cx.run_until_parked();

    for (n, (row, dest)) in [("parent-row-1", r"C:\target"), ("parent-row-2", r"C:\m")]
        .into_iter()
        .enumerate()
    {
        let (x, link) = (middle(cx, "name:x.txt"), middle(cx, row));
        let over = drag_over(cx, x, link, Modifiers::none());
        wait_hint(cx, Label::Move);
        assert_eq!(named(cx), Some(PathBuf::from(dest)), "{row}");
        cx.simulate_mouse_up(over, MouseButton::Left, Modifiers::none());
        wait_shell_in(cx, "the move", || shell.ops().len() > n);
        cx.run_until_parked();
        assert_eq!(
            shell.ops()[n],
            FileOp::Move {
                sources: vec![PathBuf::from(r"C:\m\one\x.txt")],
                dest: PathBuf::from(dest),
            },
            "{row}"
        );
    }
    assert!(shell.programs_run.lock().is_empty(), "nothing is opened");
}
