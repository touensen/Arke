// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: what other programs mark the items shown with (#743, `explorer/program_marks.rs`).
//! The processes that ask them are tested in `overlay_host.rs`.

use super::version_marks::{draws_marks, repository};
use super::*;
use crate::explorer::ViewMode;
use crate::settings::SettingsStore;
use crate::shell::MarkSource;

const DIR: &str = r"C:\work";
const BY: &str = "marked by ";

fn work() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(DIR, vec![file("locked.txt"), file("plain.txt")]);
    fs.insert_dir(r"C:\other", vec![file("locked.txt")]);
    fs
}

/// A shell with a program called `name` that marks the files whose names start with `marked`.
pub(super) fn program(
    name: &'static str,
    versions: bool,
    marked: Option<&'static str>,
) -> FakeShell {
    let shell = FakeShell::default();
    let source = MarkSource {
        name: name.into(),
        versions,
    };
    shell.mark_programs.lock().push((source, marked));
    shell
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_view_shows_a_programs_marks(cx: &mut TestAppContext) {
    let shell = Arc::new(program("Cipher", false, Some("locked")));
    let (view, cx) = setup(cx, work(), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    let marked = [("locked.txt", "Cipher")];
    draws_marks(cx, BY, &marked);
    for mode in [ViewMode::List, ViewMode::Icons, ViewMode::Photos] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.run_until_parked();
        draws_marks(cx, BY, &marked);
    }
    // Drawn again and again, each was asked for once.
    let asked = |shell: &FakeShell| {
        let questions = shell.mark_questions.lock().clone();
        let mut names: Vec<String> = questions
            .iter()
            .flat_map(|(_, names)| names.iter().map(ToString::to_string))
            .collect();
        names.sort();
        names
    };
    assert_eq!(asked(&shell), ["locked.txt", "plain.txt"]);
    // Elsewhere they are asked for anew.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\other"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\other"));
    draws_marks(cx, BY, &marked);
    assert_eq!(asked(&shell), ["locked.txt", "locked.txt", "plain.txt"]);
    // Turned off, nothing is drawn.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.status_marks = false, cx));
    });
    draws_marks(cx, BY, &[]);
}

/// A name wider than a column of the List view is at least.
const LONG: &str = "locked, with a name as long as many are in practice.txt";

/// How wide the List view's first column is.
fn list_column(cx: &mut VisualTestContext) -> gpui::Pixels {
    let column = cx.debug_bounds("list-column-0");
    column.expect("the first column").size.width
}

/// Two folders with the same names, the first one in the List view.
fn long_names(
    cx: &mut TestAppContext,
    shell: Arc<FakeShell>,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = work();
    let long = || vec![Entry::new(LONG, EntryKind::File, 1, None, 0)];
    fs.insert_dir(r"C:\long", long());
    fs.insert_dir(r"C:\synced", long());
    let (view, cx) = setup(cx, fs, shell, r"C:\long");
    wait_until(cx, &view, "load", loaded(r"C:\long"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    draws_marks(cx, BY, &[]);
    (view, cx)
}

/// #2696: the List view's columns have room for the marks after the names, which cut long names
/// off.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_list_view_makes_room_for_the_marks(cx: &mut TestAppContext) {
    const NOTHING: Option<&str> = Some("no name starts so");
    let shell = Arc::new(program("Cipher", false, NOTHING));
    let (view, cx) = long_names(cx, Arc::clone(&shell));
    let bare = list_column(cx);
    shell.mark_programs.lock()[0].1 = Some("locked");
    view.update(cx, Explorer::ask_marks_again);
    draws_marks(cx, BY, &[(LONG, "Cipher")]);
    let marked = list_column(cx);
    assert!(marked >= bare + gpui::px(20.), "{bare:?}, then {marked:?}");
    // Gone, the room goes with them.
    shell.mark_programs.lock()[0].1 = NOTHING;
    view.update(cx, Explorer::ask_marks_again);
    draws_marks(cx, BY, &[]);
    assert_eq!(list_column(cx), bare);
}

/// #2696: and in a folder kept in the cloud, where every item has a mark.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_list_view_makes_room_for_the_cloud_marks(cx: &mut TestAppContext) {
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = long_names(cx, Arc::clone(&shell));
    let bare = list_column(cx);
    shell.cloud.lock().sync_root = true;
    let synced = Path::new(r"C:\synced");
    view.update(cx, |v, cx| {
        v.navigate(synced.to_path_buf(), NavKind::New, cx);
    });
    wait_until(cx, &view, "the sync root", |v| {
        v.current_path() == Some(synced) && v.in_cloud(synced)
    });
    view.update(cx, |v, cx| v.pick_view_mode(ViewMode::List, cx));
    draws_marks(cx, "cloud: ", &[(LONG, "Local")]);
    let marked = list_column(cx);
    assert!(marked >= bare + gpui::px(20.), "{bare:?}, then {marked:?}");
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_are_asked_for_again_when_a_program_says_so(cx: &mut TestAppContext) {
    let shell = Arc::new(program("Cipher", false, Some("locked")));
    let (view, cx) = setup(cx, work(), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws_marks(cx, BY, &[("locked.txt", "Cipher")]);
    wait_shell_in(cx, "the folder is followed", || {
        shell.mark_notices.lock().is_some()
    });
    // The program encrypted the other file and tells the shell.
    shell.mark_programs.lock()[0].1 = Some("plain");
    if let Some((dir, heard)) = &*shell.mark_notices.lock() {
        assert_eq!(dir, Path::new(DIR));
        heard();
        heard();
    }
    draws_marks(cx, BY, &[("plain.txt", "Cipher")]);
}

/// #2836: some programs read a file to tell its mark, which downloads one that is online-only. None
/// is asked about, by any of the attributes that say so, nor when it became so while it waited its
/// turn; back on this PC it has its mark again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn online_only_items_are_not_asked_about(cx: &mut TestAppContext) {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let dir = Path::new(DIR);
    let file = |name: &str, attributes| Entry::new(name, EntryKind::File, 1, None, attributes);
    let fs = FakeFs::new();
    fs.insert_dir(
        DIR,
        vec![
            file("locked first.txt", 0),
            file("locked later.txt", 0),
            file("locked offline.txt", OFFLINE),
            file("locked on data.txt", RECALL_ON_DATA_ACCESS),
            file("locked on open.txt", RECALL_ON_OPEN),
        ],
    );
    let shell = Arc::new(program("Cipher", false, Some("locked")));
    let (answer, gate) = flume::unbounded();
    *shell.mark_gate.lock() = Some(gate);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    let asked = || {
        let questions = shell.mark_questions.lock().clone();
        let names = questions.into_iter().flat_map(|(_, names)| names);
        names.map(|name| name.to_string()).collect::<Vec<_>>()
    };
    wait_shell_in(cx, "the first question", || !asked().is_empty());
    assert_eq!(asked(), ["locked first.txt"]);
    // It waits its turn while the first one is asked about.
    let turned = |cx: &mut VisualTestContext, name: &'static str, attributes: u32| {
        fs.add_entry(dir, file(name, attributes));
        fs.emit_changed(dir, &[name]);
        wait_until(cx, &view, "the listing", move |v| {
            let view = v.view().expect("listed");
            let entry = view.iter().find(|e| &*e.name == name);
            entry.is_some_and(|e| e.attributes == attributes)
        });
    };
    turned(cx, "locked later.txt", OFFLINE);
    drop(answer);
    draws_marks(cx, BY, &[("locked first.txt", "Cipher")]);
    assert!(asked().iter().all(|name| name == "locked first.txt"));
    turned(cx, "locked later.txt", 0);
    let both = [
        ("locked first.txt", "Cipher"),
        ("locked later.txt", "Cipher"),
    ];
    draws_marks(cx, BY, &both);
    // The mark of one that goes online-only goes too.
    turned(cx, "locked first.txt", RECALL_ON_DATA_ACCESS);
    draws_marks(cx, BY, &[("locked later.txt", "Cipher")]);
    let names = ["locked first.txt", "locked later.txt"];
    assert!(asked().iter().all(|name| names.contains(&name.as_str())));
}

/// While a slow program answers, the list is scrolled from one end to the other: it isn't asked
/// about what went past, and only about as many items at once as it has shown to manage.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn what_was_scrolled_past_is_not_asked_about(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let files = (0..1000).map(|i| Entry::new(format!("{i:03}.txt"), EntryKind::File, 1, None, 0));
    fs.insert_dir(DIR, files.collect());
    let shell = Arc::new(program("Slow", false, Some("999")));
    let (answer, gate) = flume::unbounded();
    *shell.mark_gate.lock() = Some(gate);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    let questions = || shell.mark_questions.lock().clone();
    wait_shell_in(cx, "the first question", || questions().len() == 1);
    for _ in 0..10 {
        cx.simulate_keystrokes("pagedown");
    }
    cx.simulate_keystrokes("end");
    assert_eq!(questions().len(), 1, "it hasn't answered yet");
    drop(answer);
    draws_marks(cx, BY, &[("999.txt", "Slow")]);
    let questions = questions();
    assert_eq!(questions[0].1.len(), 1, "one item first");
    for (_, names) in &questions[1..] {
        assert!(names.iter().all(|name| **name > *"900"), "{names:?}");
    }
    for pair in questions.windows(2) {
        assert!(pair[1].1.len() <= pair[0].1.len() * 2, "{questions:?}");
    }
}

/// One silence isn't the end of a program's marks: it is asked again with the next change.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_program_that_was_silent_once_is_asked_again(cx: &mut TestAppContext) {
    let shell = Arc::new(program("Slow", false, None));
    let fs = work();
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    // Silent on one item, it is still asked about the other, and about each only once.
    wait_shell_in(cx, "both questions", || {
        shell.mark_questions.lock().len() == 2
    });
    draws_marks(cx, BY, &[]);
    assert_eq!(shell.mark_questions.lock().len(), 2);
    shell.mark_programs.lock()[0].1 = Some("locked");
    fs.add_file(Path::new(DIR), "locked too.txt", 1);
    fs.emit_changed(Path::new(DIR), &["locked too.txt"]);
    let marked = [("locked too.txt", "Slow"), ("locked.txt", "Slow")];
    draws_marks(cx, BY, &marked);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_program_that_hangs_leaves_the_others_marks(cx: &mut TestAppContext) {
    let shell = Arc::new(program("Broken", false, None));
    *shell.mark_silence.lock() = Duration::from_secs(3600);
    let cipher = MarkSource {
        name: "Cipher".into(),
        versions: false,
    };
    shell.mark_programs.lock().push((cipher, Some("locked")));
    let fs = work();
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws_marks(cx, BY, &[("locked.txt", "Cipher")]);
    fs.add_file(Path::new(DIR), "locked too.txt", 1);
    fs.emit_changed(Path::new(DIR), &["locked too.txt"]);
    draws_marks(
        cx,
        BY,
        &[("locked too.txt", "Cipher"), ("locked.txt", "Cipher")],
    );
    let questions = shell.mark_questions.lock().clone();
    let broken = questions.iter().filter(|(source, _)| *source == 0);
    assert_eq!(broken.count(), 1, "asked nothing while it is left alone");
}

/// What Arke reads from Git itself isn't asked of a program that marks it too, which is asked
/// elsewhere.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn version_control_programs_are_not_asked_in_a_working_copy(cx: &mut TestAppContext) {
    let fs = repository();
    fs.insert_dir(
        r"C:\plain",
        vec![Entry::new("new.txt", EntryKind::File, 1, None, 0)],
    );
    let shell = Arc::new(program("Tortoise", true, Some("new")));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\repo");
    wait_until(cx, &view, "load", loaded(r"C:\repo"));
    draws_marks(
        cx,
        "version: ",
        &[
            ("changed.txt", "Added"),
            ("new.txt", "Untracked"),
            ("src", "Added"),
        ],
    );
    draws_marks(cx, BY, &[]);
    assert_eq!(shell.mark_questions.lock().len(), 0);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\plain"));
    draws_marks(cx, BY, &[("new.txt", "Tortoise")]);
}
