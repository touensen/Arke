// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the marks of what Git says of an item (#271, `explorer/version_marks.rs`). How a
//! working copy is read is tested in `arke-core` (`vcs/tests.rs`), with real repositories.

use std::collections::BTreeMap;

use super::*;
use crate::explorer::{ViewMode, drawn};
use crate::settings::SettingsStore;

const DIR: &str = r"C:\repo";
const RECORDS: &str = r"C:\repo\.git";

/// An index with `files`: their name and their size when they were added.
fn index(files: &[(&str, u32)]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(2_u32.to_be_bytes());
    bytes.extend(u32::try_from(files.len()).unwrap().to_be_bytes());
    for (name, size) in files {
        // Last seen a second after 1970.
        let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        entry.extend([0; 12]);
        entry.extend(0o100_644_u32.to_be_bytes());
        entry.extend([0; 8]);
        entry.extend(size.to_be_bytes());
        entry.extend([7; 20]);
        entry.extend(u16::try_from(name.len()).unwrap().to_be_bytes());
        entry.extend(name.as_bytes());
        // One zero at least, up to a multiple of eight.
        entry.resize((entry.len() + 8) & !7, 0);
        bytes.extend(entry);
    }
    bytes.extend([0; 20]);
    bytes
}

/// A repository without a commit yet: `new.txt` wasn't added, the others were.
pub(super) fn repository() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let file = |name: &str, size| Entry::new(name, EntryKind::File, size, None, 0);
    let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    fs.insert_dir(
        DIR,
        vec![
            folder(".git"),
            folder("src"),
            file("changed.txt", 9),
            file("new.txt", 1),
        ],
    );
    fs.insert_dir(
        RECORDS,
        vec![folder("objects"), file("HEAD", 1), file("index", 1)],
    );
    fs.insert_dir(r"C:\repo\src", vec![file("deep.txt", 5)]);
    fs.set_content(r"C:\repo\.git\HEAD", b"ref: refs/heads/main\n".to_vec());
    fs.set_content(
        r"C:\repo\.git\index",
        index(&[("changed.txt", 4), ("src/deep.txt", 4)]),
    );
    fs
}

fn dated(name: &str, kind: EntryKind, size: u64, seconds: u64) -> Entry {
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    Entry::new(name, kind, size, Some(modified), 0)
}

/// Adds the repository `dir` to `fs`, with one commit that has the file `same.txt` as it is, and
/// `changed.txt`, as it is too unless it is `changed`. `some.log` is ignored.
fn committed(fs: &FakeFs, dir: &str, changed: bool) {
    let dir = Path::new(dir);
    let file = |name: &str, size| dated(name, EntryKind::File, size, 1);
    let size = if changed { 9 } else { 4 };
    fs.insert_dir(
        dir,
        vec![
            file(".gitignore", 5),
            file("changed.txt", size),
            file("same.txt", 4),
            file("some.log", 1),
        ],
    );
    fs.set_content(dir.join(".gitignore"), b"*.log".to_vec());
    let git = dir.join(".git");
    fs.insert_dir(&git, vec![dated("index", EntryKind::File, 1, 2)]);
    let names = [(".gitignore", 5), ("changed.txt", 4), ("same.txt", 4)];
    fs.set_content(git.join("index"), index(&names));
    fs.set_content(git.join("HEAD"), "1".repeat(40).into_bytes());
    // Its objects: the commit, and the folder in it.
    let mut tree = Vec::new();
    for (name, _) in names {
        tree.extend(format!("100644 {name}\0").into_bytes());
        tree.extend([7; 20]);
    }
    let commit = format!("tree {}\n", "2".repeat(40)).into_bytes();
    for (id, kind, content) in [("1", "commit", commit), ("2", "tree", tree)] {
        let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
        std::io::Write::write_all(
            &mut packed,
            &[format!("{kind} {}\0", content.len()).as_bytes(), &content].concat(),
        )
        .unwrap();
        let at = git.join("objects").join(id.repeat(2)).join(id.repeat(38));
        fs.set_content(at, packed.finish().unwrap());
    }
}

/// The marks of the `kind` drawn now ("version: ", "marked by "), by item.
fn marks(cx: &mut VisualTestContext, kind: &str) -> BTreeMap<String, String> {
    drawn::take();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    drawn::take()
        .into_iter()
        .filter_map(|(name, marks)| {
            let mark = marks.iter().find_map(|mark| mark.strip_prefix(kind))?;
            Some((name, mark.to_owned()))
        })
        .collect()
}

/// Draws until the marks of version control are `want`.
fn draws(cx: &mut VisualTestContext, want: &[(&str, &str)]) {
    draws_marks(cx, "version: ", want);
}

/// Draws until the marks of the `kind` are `want`.
pub(super) fn draws_marks(cx: &mut VisualTestContext, kind: &str, want: &[(&str, &str)]) {
    let want: BTreeMap<String, String> = want
        .iter()
        .map(|(name, mark)| ((*name).to_owned(), (*mark).to_owned()))
        .collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // The time between two reads.
        cx.executor().advance_clock(Duration::from_secs(1));
        let got = marks(cx, kind);
        if got == want {
            return;
        }
        assert!(Instant::now() < deadline, "drew {got:?}, not {want:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const FIRST: [(&str, &str); 3] = [
    ("changed.txt", "Added"),
    ("new.txt", "Untracked"),
    ("src", "Added"),
];

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_view_marks_what_git_says(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, repository(), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    // A screen reader is told too.
    screen::connect(cx);
    let says = |cx: &mut VisualTestContext, name: &str, words: &str| {
        let screen = screen::Screen::read(cx);
        let told = screen
            .nodes()
            .any(|node| node.label().contains(name) && node.label().contains(words));
        assert!(told, "{name} isn't told to be {words:?}");
    };
    says(cx, "changed", &t!("version.added"));
    says(cx, "new", &t!("version.untracked"));
    for mode in [
        ViewMode::List,
        ViewMode::Icons,
        ViewMode::Photos,
        ViewMode::Columns,
    ] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.run_until_parked();
        draws(cx, &FIRST);
    }
}

/// What is as it was committed has a check, and what is ignored nothing: they are told apart.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn unchanged_items_have_a_check_and_ignored_ones_none(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    committed(&fs, DIR, true);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    let want = [
        (".gitignore", "Unchanged"),
        ("changed.txt", "Modified"),
        ("same.txt", "Unchanged"),
    ];
    draws(cx, &want);
    screen::connect(cx);
    let words = t!("version.unchanged");
    let screen = screen::Screen::read(cx);
    let told = |name: &str| {
        let mut nodes = screen.nodes();
        nodes.any(|node| node.label().contains(name) && node.label().contains(&*words))
    };
    assert!(told("same") && !told("changed") && !told("some"));
    for mode in [ViewMode::List, ViewMode::Icons, ViewMode::Columns] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.run_until_parked();
        draws(cx, &want);
    }
}

const PROJECTS: &str = r"C:\projects";

/// Projects next to each other: `done` has no changes, `busy` has, `plain` is none.
fn projects() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let folder = |name: &str| dated(name, EntryKind::Dir, 0, 1);
    fs.insert_dir(
        PROJECTS,
        vec![folder("busy"), folder("done"), folder("plain")],
    );
    committed(&fs, r"C:\projects\busy", true);
    committed(&fs, r"C:\projects\done", false);
    fs.insert_dir(r"C:\projects\plain", Vec::new());
    fs
}

/// How often the index of the project `name` was read.
fn reads(fs: &FakeFs, name: &str) -> usize {
    let index = Path::new(PROJECTS).join(name).join(".git").join("index");
    fs.read_paths()
        .iter()
        .filter(|path| **path == index)
        .count()
}

/// From the folder they are in, projects have the mark of what is in them, and not that of a
/// program besides, which marks the others. Expanded, their items have theirs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn projects_are_marked_in_the_folder_they_are_in(cx: &mut TestAppContext) {
    let fs = projects();
    let shell = Arc::new(super::program_marks::program("Tortoise", true, Some("")));
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, PROJECTS);
    wait_until(cx, &view, "load", loaded(PROJECTS));
    let marked = [("busy", "Modified"), ("done", "Unchanged")];
    draws(cx, &marked);
    draws_marks(cx, "marked by ", &[("plain", "Tortoise")]);

    // Only the one whose folder changed is read again, and a new one.
    let before = reads(&fs, "busy");
    let dir = Path::new(PROJECTS);
    fs.remove(dir, "done");
    fs.add_entry(dir, dated("done", EntryKind::Dir, 0, 5));
    committed(&fs, r"C:\projects\new", false);
    fs.emit_changed(dir, &["done", "new"]);
    let all = [
        ("busy", "Modified"),
        ("done", "Unchanged"),
        ("new", "Unchanged"),
    ];
    draws(cx, &all);
    assert_eq!(reads(&fs, "busy"), before);
    assert!(reads(&fs, "done") > 1);

    // Something in it changed that this folder doesn't tell: seen once the window is come back to.
    let changed = Path::new(r"C:\projects\busy");
    fs.remove(changed, "changed.txt");
    fs.add_entry(changed, dated("changed.txt", EntryKind::File, 4, 1));
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    draws(cx, &all.map(|(name, _)| (name, "Unchanged")));
}

/// A project that takes long holds up neither the others' marks nor the way out of the folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn projects_are_marked_one_by_one(cx: &mut TestAppContext) {
    let fs = projects();
    let slow = r"C:\projects\done\.git\index";
    fs.hang(slow);
    let shell = Arc::new(super::program_marks::program("Tortoise", true, Some("")));
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, PROJECTS);
    wait_until(cx, &view, "load", loaded(PROJECTS));
    draws(cx, &[("busy", "Modified")]);
    // Its mark is on the way: no other program's stands in for it.
    draws_marks(cx, "marked by ", &[("plain", "Tortoise")]);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\projects\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\projects\plain"));
    draws(cx, &[]);
    fs.release(Path::new(slow));
    draws(cx, &[]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_follow_the_records_the_files_and_the_window(cx: &mut TestAppContext) {
    let fs = repository();
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    // Added with git: only its records change.
    fs.set_content(
        r"C:\repo\.git\index",
        index(&[("changed.txt", 4), ("new.txt", 1), ("src/deep.txt", 4)]),
    );
    fs.emit_changed(Path::new(RECORDS), &["index.lock"]);
    cx.run_until_parked();
    draws(cx, &FIRST);
    fs.emit_changed(Path::new(RECORDS), &["index"]);
    draws(
        cx,
        &[
            ("changed.txt", "Added"),
            ("new.txt", "Added"),
            ("src", "Added"),
        ],
    );
    // A new file in the folder shown.
    fs.add_file(Path::new(DIR), "later.txt", 1);
    fs.emit_changed(Path::new(DIR), &["later.txt"]);
    draws(
        cx,
        &[
            ("changed.txt", "Added"),
            ("later.txt", "Untracked"),
            ("new.txt", "Added"),
            ("src", "Added"),
        ],
    );
}

/// Draws until a read found that the records can't be read.
fn wait_unread(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !view.read_with(cx, |v, _| v.version_marks.unread()) {
        assert!(Instant::now() < deadline, "the records weren't read");
        std::thread::sleep(Duration::from_millis(5));
        // The time between two reads.
        cx.executor().advance_clock(Duration::from_secs(1));
        marks(cx, "version: ");
    }
}

/// Records that another program holds for a moment take no mark away, and are heard of again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_stay_while_the_records_cant_be_read(cx: &mut TestAppContext) {
    let fs = repository();
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    let at = r"C:\repo\.git\index";
    fs.clear_content(at);
    fs.emit_changed(Path::new(RECORDS), &["index"]);
    wait_unread(cx, &view);
    let shown = marks(cx, "version: ");
    assert_eq!(shown.len(), FIRST.len(), "{shown:?}");
    assert!(view.read_with(cx, |v, _| v.version_marks.in_working_copy()));
    fs.set_content(at, index(&[("new.txt", 1)]));
    fs.emit_changed(Path::new(RECORDS), &["index"]);
    draws(
        cx,
        &[
            ("changed.txt", "Untracked"),
            ("new.txt", "Added"),
            ("src", "Untracked"),
        ],
    );
}

/// Records that couldn't be read the first time are read when the window is come back to.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn records_unread_at_first_are_read_again(cx: &mut TestAppContext) {
    let fs = repository();
    let at = r"C:\repo\.git\index";
    fs.clear_content(at);
    let folder = r"C:\repo\src";
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), folder);
    wait_until(cx, &view, "load", loaded(folder));
    wait_unread(cx, &view);
    draws(cx, &[]);
    fs.set_content(at, index(&[("src/deep.txt", 4)]));
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    draws(cx, &[("deep.txt", "Added")]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_can_be_turned_off_and_leave_with_the_folder(cx: &mut TestAppContext) {
    let fs = repository();
    fs.insert_dir(
        r"C:\plain",
        vec![Entry::new("new.txt", EntryKind::File, 1, None, 0)],
    );
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    assert!(view.update(cx, |v, _| v.version_marks.in_working_copy()));
    let set = |cx: &mut VisualTestContext, on: bool| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.status_marks = on, cx));
        });
        cx.run_until_parked();
    };
    set(cx, false);
    draws(cx, &[]);
    set(cx, true);
    draws(cx, &FIRST);
    // Elsewhere nothing is marked, and the records aren't watched any more.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\plain"));
    draws(cx, &[]);
    wait_shell_in(cx, "the watch closes", || {
        fs.watcher_count(Path::new(RECORDS)) == 0
    });
}
