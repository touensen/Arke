// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a rename from the box onto a name something else has (#2150) asks what File Explorer
//! asks: a file gets the first free number, a folder is merged into the one with the name. The
//! fake shell works on the fake file system here (`FakeShell::disk`), so what a merge leaves where
//! is looked at, not only what was asked of the shell.

use super::rename::listed;
use super::*;
use crate::explorer::Choice;
use crate::shell::{PutBack, SettledOp, Undo};

const R: &str = r"C:\r";
const ALPHA: &str = r"C:\r\alpha";
const BETA: &str = r"C:\r\beta";

// ───────────────────────── The disk behind the fake shell ─────────────────────────

fn leaf(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// Whether something else than `path` has the name `name` in its folder. Background thread.
pub(super) fn has_another(fs: &FakeFs, path: &Path, name: &str) -> bool {
    use arke_core::Fs as _;
    !leaf(path).eq_ignore_ascii_case(name) && fs.stat(&path.with_file_name(name)).is_ok()
}

/// Moves one item, over a file of the same name if there is one. Background thread.
fn shift(fs: &FakeFs, from: &Path, to: &Path) {
    use arke_core::Fs as _;
    let entry = fs.stat(from).unwrap();
    let (left, reached) = (from.parent().unwrap(), to.parent().unwrap());
    if entry.is_dir_like() {
        fs.rename_dir(from, to);
    } else {
        fs.remove(left, &leaf(from));
        fs.add_entry(reached, entry.renamed(&leaf(to)));
    }
    fs.emit_changed(left, &[&leaf(from)]);
    fs.emit_changed(reached, &[&leaf(to)]);
}

/// Does the settled move `op` as the platform layer does: each item goes where it lands, then the
/// folders it emptied go, each only if nothing is left in it. Background thread.
pub(super) fn run_settled(fs: &FakeFs, op: &SettledOp) -> Option<Undo> {
    use arke_core::Fs as _;
    let mut moved = Vec::new();
    for item in &op.items {
        let to = item.target().unwrap();
        shift(fs, &item.source, &to);
        moved.push(PutBack {
            now: to.to_string_lossy().into_owned(),
            parent: item.source.parent().unwrap().to_path_buf(),
            name: leaf(&item.source),
        });
    }
    for folder in &op.emptied {
        if fs.read_dir(folder).unwrap().next().is_none() {
            fs.remove_dir(folder);
            fs.emit_changed(folder.parent().unwrap(), &[&leaf(folder)]);
        }
    }
    (!moved.is_empty()).then_some(Undo::PutBack(moved))
}

/// Puts moved items back, in folders made again where they are gone. Background thread.
pub(super) fn put_back(fs: &FakeFs, undo: &Undo) {
    use arke_core::Fs as _;
    let Undo::PutBack(items) = undo else {
        return;
    };
    for item in items {
        if fs.stat(&item.parent).is_err() {
            fs.insert_dir(item.parent.clone(), Vec::new());
            for made in item.parent.ancestors() {
                if let Some(parent) = made.parent() {
                    fs.emit_changed(parent, &[&leaf(made)]);
                }
            }
        }
        shift(fs, Path::new(&item.now), &item.parent.join(&item.name));
    }
}

// ───────────────────────── Helpers ─────────────────────────

/// A file with a date, which one of the same name can replace.
fn dated(name: &str, size: u64) -> Entry {
    let modified = SystemTime::UNIX_EPOCH + Duration::from_hours(size);
    Entry::new(name, EntryKind::File, size, Some(modified), 0)
}

/// `C:\r` with `entries`, shown, and a shell that works on it.
fn open(
    cx: &mut TestAppContext,
    entries: Vec<Entry>,
) -> (
    Entity<Explorer>,
    &mut VisualTestContext,
    Arc<FakeFs>,
    Arc<FakeShell>,
) {
    let fs = FakeFs::new();
    fs.insert_dir(R, entries);
    let (view, cx, shell) = show(cx, &fs);
    (view, cx, fs, shell)
}

fn show<'a>(
    cx: &'a mut TestAppContext,
    fs: &Arc<FakeFs>,
) -> (Entity<Explorer>, &'a mut VisualTestContext, Arc<FakeShell>) {
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(fs, &shell);
    *shell.disk.lock() = Some(Arc::clone(fs));
    let (view, cx) = setup(cx, Arc::clone(fs), Arc::clone(&shell), R);
    wait_until(cx, &view, "load", loaded(R));
    wait_watcher(fs, Path::new(R));
    (view, cx, shell)
}

/// `C:\r` with the folders `alpha` and `beta`, each holding what is given.
fn two_folders(alpha: Vec<Entry>, beta: Vec<Entry>) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(ALPHA, alpha);
    fs.insert_dir(BETA, beta);
    fs
}

/// Types `name` in the rename box of the item `keys` go to, and commits it.
fn rename(cx: &mut VisualTestContext, keys: &str, name: &str) {
    cx.simulate_keystrokes(keys);
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input(name);
    cx.simulate_keystrokes("enter");
}

/// The open confirmation: title, text and what its confirm button says.
type Question = (String, String, String);

fn question(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<Question> {
    view.update(cx, |v, _| {
        Some((v.confirm_title()?, v.confirm_body()?, v.confirm_ok_label()?))
    })
}

fn wait_asked(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Question {
    wait_until(cx, view, "a question", |v| v.confirm_title().is_some());
    question(view, cx).unwrap()
}

/// What is asked about the file `name`, which can be named `free` instead.
fn number_it(name: &str, free: &str) -> Question {
    (
        t!("confirm.taken_file_title").into_owned(),
        t!("confirm.taken_file_body", name = name, free = free).into_owned(),
        t!("confirm.ext_ok").into_owned(),
    )
}

/// What is asked about a folder given the name of the folder `name`.
fn merge_into(name: &str) -> Question {
    (
        t!("confirm.taken_folder_title").into_owned(),
        t!("confirm.taken_folder_body", name = name).into_owned(),
        t!("confirm.taken_folder_ok").into_owned(),
    )
}

/// The rename box: the item it is on, and its text.
fn rename_box(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<(String, String)> {
    view.update(cx, |v, cx| {
        let renaming = v.renaming.as_ref()?;
        let text = renaming.input.read(cx).text().to_owned();
        Some((renaming.name.to_string(), text))
    })
}

fn renamed(name: &str, to: &str) -> FileOp {
    FileOp::Rename {
        path: Path::new(R).join(name),
        new_name: to.into(),
    }
}

/// The one copy or move that ran.
fn only_settled(shell: &FakeShell) -> SettledOp {
    let settled = shell.settled.lock().clone();
    assert_eq!(settled.len(), 1);
    settled[0].clone()
}

/// What a folder holds, in name order.
fn inside(fs: &Arc<FakeFs>, dir: &'static str) -> Vec<String> {
    let mut names = listed(fs, dir);
    names.sort_unstable();
    names
}

/// Waits until nothing runs and `C:\r` lists `expected`, given in the order of their characters.
fn wait_names(view: &Entity<Explorer>, cx: &mut VisualTestContext, expected: &[&str]) {
    wait_until(cx, view, "the folder as expected", |v| {
        let mut listed = names(v);
        listed.sort_unstable();
        v.running.count() == 0 && listed == expected
    });
}

fn no_error(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
}

// ───────────────────────── Files ─────────────────────────

/// A file given another file's name: Arke asks about the first free number, hidden items counted,
/// and the file gets it and is selected.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_given_a_taken_name_is_numbered_when_the_user_agrees(cx: &mut TestAppContext) {
    const HIDDEN: u32 = 2;
    let hidden = Entry::new("two (2).txt", EntryKind::File, 1, None, HIDDEN);
    let entries = vec![file("one.txt", 1), file("two.txt", 1), hidden];
    let (view, cx, _fs, shell) = open(cx, entries);
    rename(cx, "home", "two.txt");
    assert_eq!(
        wait_asked(&view, cx),
        number_it("one.txt", "two (3).txt"),
        "the first free number"
    );
    no_error(&view, cx);
    cx.simulate_keystrokes("enter");
    wait_names(&view, cx, &["two (3).txt", "two.txt"]);
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["two (3).txt"]);
    no_error(&view, cx);
    assert_eq!(
        shell.ops(),
        [
            renamed("one.txt", "two.txt"),
            renamed("one.txt", "two (3).txt")
        ]
    );
}

/// Saying no renames nothing and brings the box back with what was typed, with no failure notice.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn saying_no_to_a_number_brings_the_box_back(cx: &mut TestAppContext) {
    let entries = vec![file("one.txt", 1), file("two.txt", 1)];
    let (view, cx, _fs, shell) = open(cx, entries);
    rename(cx, "home", "two.txt");
    wait_asked(&view, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "the box is back", |v| v.renaming.is_some());
    assert_eq!(
        rename_box(&view, cx),
        Some(("one.txt".to_owned(), "two.txt".to_owned()))
    );
    assert_eq!(question(&view, cx), None);
    no_error(&view, cx);
    assert_eq!(shell.ops(), [renamed("one.txt", "two.txt")]);
}

/// The free name is taken while the question is up: it is asked again with the next one, numbered
/// from the name the user typed.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_free_name_taken_meanwhile_is_asked_about_again(cx: &mut TestAppContext) {
    let entries = vec![file("one.txt", 1), file("two.txt", 1)];
    let (view, cx, fs, _shell) = open(cx, entries);
    rename(cx, "home", "two.txt");
    assert_eq!(wait_asked(&view, cx), number_it("one.txt", "two (2).txt"));
    fs.add_file(Path::new(R), "two (2).txt", 1);
    cx.simulate_keystrokes("enter");
    let again = number_it("one.txt", "two (3).txt");
    wait_until(cx, &view, "asked again", |v| {
        v.confirm_body().as_ref() == Some(&again.1)
    });
    // The list hears of it only now: the question came from the disk.
    fs.emit_changed(Path::new(R), &["two (2).txt"]);
    cx.simulate_keystrokes("enter");
    wait_names(&view, cx, &["two (2).txt", "two (3).txt", "two.txt"]);
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["two (3).txt"]);
}

/// The changed extension is asked about first, then the taken name.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_new_extension_is_asked_about_before_the_taken_name(cx: &mut TestAppContext) {
    let entries = vec![file("one.md", 1), file("two.txt", 1)];
    let (view, cx, _fs, shell) = open(cx, entries);
    rename(cx, "home", "two.txt");
    let (title, ..) = wait_asked(&view, cx);
    assert_eq!(title, t!("confirm.ext_title"));
    assert!(shell.ops().is_empty());
    cx.simulate_keystrokes("enter");
    let asked = number_it("one.md", "two (2).txt");
    wait_until(cx, &view, "the taken name", |v| {
        v.confirm_title().as_ref() == Some(&asked.0)
    });
    assert_eq!(question(&view, cx), Some(asked));
    cx.simulate_keystrokes("enter");
    wait_names(&view, cx, &["two (2).txt", "two.txt"]);
}

/// Only the case of the name changes: renamed, nothing is asked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changing_only_the_case_asks_nothing(cx: &mut TestAppContext) {
    let (view, cx, _fs, shell) = open(cx, vec![file("three.txt", 1)]);
    rename(cx, "home", "THREE.txt");
    wait_names(&view, cx, &["THREE.txt"]);
    assert_eq!(question(&view, cx), None);
    no_error(&view, cx);
    assert_eq!(shell.ops(), [renamed("three.txt", "THREE.txt")]);
}

/// A folder given a file's name, or a file a folder's: there is nothing to offer, so the notice
/// says the name is taken and the box comes back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_and_a_folder_never_ask(cx: &mut TestAppContext) {
    let entries = vec![dir("alpha"), file("one", 1), file("two", 1)];
    let (view, cx, _fs, _shell) = open(cx, entries);
    for (keys, name, to) in [("home", "alpha", "two"), ("home down", "one", "alpha")] {
        rename(cx, keys, to);
        wait_until(cx, &view, "the box is back", |v| {
            v.renaming.as_ref().is_some_and(|r| &*r.name == name) && v.error.is_some()
        });
        assert_eq!(
            rename_box(&view, cx),
            Some((name.to_owned(), to.to_owned()))
        );
        assert_eq!(question(&view, cx), None);
        cx.simulate_keystrokes("escape");
        wait_until(cx, &view, "given up", |v| v.renaming.is_none());
    }
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        ["alpha", "one", "two"],
        "nothing was renamed"
    );
}

/// The user went on to something else before the refusal came: nothing is asked over it, and the
/// notice says the rename failed.
fn went_on(cx: &mut TestAppContext, on: impl FnOnce(&Entity<Explorer>, &mut VisualTestContext)) {
    let fs = FakeFs::new();
    fs.insert_dir(R, vec![file("one.txt", 1), file("two.txt", 1)]);
    fs.insert_dir(r"C:\other", vec![file("x.txt", 1)]);
    let (view, cx, shell) = show(cx, &fs);
    let (go, gate) = flume::unbounded();
    *shell.op_gate.lock() = Some(gate);
    rename(cx, "home", "two.txt");
    on(&view, cx);
    go.send(()).unwrap();
    wait_until(cx, &view, "the notice", |v| v.error.is_some());
    cx.run_until_parked();
    assert_eq!(question(&view, cx), None);
    assert_eq!(rename_box(&view, cx), None);
    assert_eq!(shell.ops(), [renamed("one.txt", "two.txt")]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn nothing_is_asked_in_another_folder(cx: &mut TestAppContext) {
    went_on(cx, |view, cx| {
        view.update(cx, |v, cx| {
            v.navigate(PathBuf::from(r"C:\other"), NavKind::New, cx);
        });
        wait_until(cx, view, "the other folder", loaded(r"C:\other"));
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn nothing_is_asked_once_another_item_is_picked(cx: &mut TestAppContext) {
    went_on(cx, |view, cx| {
        cx.simulate_keystrokes("home");
        assert_eq!(view.update(cx, |v, _| selected_names(v)), ["one.txt"]);
    });
}

/// Nor over the next item's rename box, after Tab.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn nothing_is_asked_over_the_next_rename_box(cx: &mut TestAppContext) {
    let entries = vec![file("one.txt", 1), file("two.txt", 1)];
    let (view, cx, _fs, _shell) = open(cx, entries);
    cx.simulate_keystrokes("home f2 ctrl-a");
    cx.simulate_input("two.txt");
    cx.simulate_keystrokes("tab");
    wait_until(cx, &view, "the notice", |v| v.error.is_some());
    cx.run_until_parked();
    assert_eq!(question(&view, cx), None);
    let (name, _) = rename_box(&view, cx).expect("the next item's box");
    assert_eq!(name, "two.txt");
}

// ───────────────────────── Folders ─────────────────────────

/// A folder given another folder's name: once the user agrees, everything in it goes into the
/// other, folders of the same name merge too, and it is gone. Ctrl+Z brings it back as it was, and
/// Ctrl+Y merges it again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_given_a_folders_name_is_merged_when_the_user_agrees(cx: &mut TestAppContext) {
    let fs = two_folders(vec![file("a.txt", 1)], vec![file("b.txt", 1)]);
    fs.insert_dir(r"C:\r\alpha\sub", vec![file("deep.txt", 1)]);
    fs.insert_dir(r"C:\r\beta\sub", vec![file("other.txt", 1)]);
    let (view, cx, shell) = show(cx, &fs);
    rename(cx, "home", "beta");
    assert_eq!(wait_asked(&view, cx), merge_into("beta"));
    no_error(&view, cx);
    assert!(shell.settled.lock().is_empty(), "nothing moves before that");

    let merged = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        wait_names(view, cx, &["beta"]);
        assert_eq!(inside(&fs, BETA), ["a.txt", "b.txt", "sub"]);
        assert_eq!(inside(&fs, r"C:\r\beta\sub"), ["deep.txt", "other.txt"]);
        no_error(view, cx);
    };
    cx.simulate_keystrokes("enter");
    merged(&view, cx);
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["beta"]);
    assert_eq!(view.update(cx, |v, _| v.conflict_rows()), None);
    let emptied = shell.settled.lock()[0].emptied.clone();
    assert_eq!(emptied, [r"C:\r\alpha\sub", ALPHA].map(PathBuf::from));

    cx.simulate_keystrokes("ctrl-z");
    wait_names(&view, cx, &["alpha", "beta"]);
    assert_eq!(inside(&fs, ALPHA), ["a.txt", "sub"]);
    assert_eq!(inside(&fs, r"C:\r\alpha\sub"), ["deep.txt"]);
    assert_eq!(inside(&fs, BETA), ["b.txt", "sub"]);
    assert_eq!(inside(&fs, r"C:\r\beta\sub"), ["other.txt"]);

    cx.simulate_keystrokes("ctrl-y");
    merged(&view, cx);
    assert!(shell.unsettled.lock().is_empty());
}

/// Saying no to the merge changes nothing and brings the box back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn saying_no_to_a_merge_brings_the_box_back(cx: &mut TestAppContext) {
    let fs = two_folders(vec![file("a.txt", 1)], vec![file("b.txt", 1)]);
    let (view, cx, shell) = show(cx, &fs);
    rename(cx, "home", "beta");
    wait_asked(&view, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "the box is back", |v| v.renaming.is_some());
    assert_eq!(
        rename_box(&view, cx),
        Some(("alpha".to_owned(), "beta".to_owned()))
    );
    no_error(&view, cx);
    assert!(shell.settled.lock().is_empty());
    assert_eq!(inside(&fs, ALPHA), ["a.txt"]);
    assert_eq!(inside(&fs, BETA), ["b.txt"]);
}

/// Merges `alpha` (`a.txt`, `same.txt`) into `beta` (`same.txt`) up to the question about
/// `same.txt`, which is in both.
fn clashing(
    cx: &mut TestAppContext,
) -> (
    Entity<Explorer>,
    &mut VisualTestContext,
    Arc<FakeFs>,
    Arc<FakeShell>,
) {
    let fs = two_folders(
        vec![dated("a.txt", 1), dated("same.txt", 2)],
        vec![dated("same.txt", 1)],
    );
    let (view, cx, shell) = show(cx, &fs);
    rename(cx, "home", "beta");
    wait_asked(&view, cx);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "asks inside", |v| v.conflict_rows().is_some());
    let rows = view.update(cx, |v, _| v.conflict_rows()).unwrap();
    assert_eq!(rows, [("same.txt".to_owned(), true, Choice::KeepBoth)]);
    assert!(shell.settled.lock().is_empty(), "nothing moves before that");
    (view, cx, fs, shell)
}

/// A clash inside the merge is asked about as in any move. Skipped, that file stays where it was,
/// and so does its folder; the rest goes, and nothing is replaced.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_skipped_in_a_merge_stays_with_its_folder(cx: &mut TestAppContext) {
    let (view, cx, fs, shell) = clashing(cx);
    cx.simulate_keystrokes("3 enter");
    wait_until(cx, &view, "merged", |v| {
        v.running.count() == 0 && !shell.settled.lock().is_empty()
    });
    wait_names(&view, cx, &["alpha", "beta"]);
    assert_eq!(inside(&fs, ALPHA), ["same.txt"]);
    assert_eq!(inside(&fs, BETA), ["a.txt", "same.txt"]);
    let op = only_settled(&shell);
    let moved: Vec<&Path> = op.items.iter().map(|item| item.source.as_path()).collect();
    assert_eq!(moved, [Path::new(r"C:\r\alpha\a.txt")]);
    assert!(op.replaced.is_empty());

    // Undone, what was moved is back beside it.
    cx.simulate_keystrokes("ctrl-z");
    wait_until(cx, &view, "undone", |v| {
        v.running.count() == 0 && !shell.undone.lock().is_empty()
    });
    assert_eq!(inside(&fs, ALPHA), ["a.txt", "same.txt"]);
    assert_eq!(inside(&fs, BETA), ["same.txt"]);
}

/// Replaced because the user said so: the folder is empty then, and goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_replaced_in_a_merge_lets_the_folder_go(cx: &mut TestAppContext) {
    let (view, cx, fs, shell) = clashing(cx);
    cx.simulate_keystrokes("2 enter");
    wait_names(&view, cx, &["beta"]);
    assert_eq!(inside(&fs, BETA), ["a.txt", "same.txt"]);
    let op = only_settled(&shell);
    assert_eq!(op.replaced.len(), 1);
    assert_eq!(op.replaced[0].path, Path::new(r"C:\r\beta\same.txt"));
}

/// Both kept: the file goes under another name, and the folder goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_kept_beside_another_in_a_merge_lets_the_folder_go(cx: &mut TestAppContext) {
    let (view, cx, fs, _shell) = clashing(cx);
    cx.simulate_keystrokes("1 enter");
    wait_names(&view, cx, &["beta"]);
    assert_eq!(inside(&fs, BETA), ["a.txt", "same (2).txt", "same.txt"]);
}

/// Esc in the question about what clashes moves nothing at all.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn cancelling_a_merge_at_its_clash_moves_nothing(cx: &mut TestAppContext) {
    let (view, cx, fs, shell) = clashing(cx);
    cx.simulate_keystrokes("escape");
    wait_names(&view, cx, &["alpha", "beta"]);
    assert!(shell.settled.lock().is_empty());
    assert_eq!(inside(&fs, ALPHA), ["a.txt", "same.txt"]);
    assert_eq!(inside(&fs, BETA), ["same.txt"]);
}

/// Everything in the folder clashes and is skipped: nothing runs, and the folder stays.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_with_everything_skipped_changes_nothing(cx: &mut TestAppContext) {
    let fs = two_folders(vec![dated("same.txt", 2)], vec![dated("same.txt", 1)]);
    let (view, cx, shell) = show(cx, &fs);
    rename(cx, "home", "beta");
    wait_asked(&view, cx);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "asks inside", |v| v.conflict_rows().is_some());
    cx.simulate_keystrokes("3 enter");
    wait_names(&view, cx, &["alpha", "beta"]);
    assert!(shell.settled.lock().is_empty());
    assert_eq!(inside(&fs, ALPHA), ["same.txt"]);
    no_error(&view, cx);
}

/// A merge the system refuses part of: the notice says so, and the folder stays with what is left
/// in it. No other name would help, so the rename box doesn't come back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_failed_merge_leaves_the_folder(cx: &mut TestAppContext) {
    let fs = two_folders(vec![file("a.txt", 1)], vec![file("b.txt", 1)]);
    let (view, cx, shell) = show(cx, &fs);
    shell
        .deny_settled
        .lock()
        .push(PathBuf::from(r"C:\r\alpha\a.txt"));
    rename(cx, "home", "beta");
    wait_asked(&view, cx);
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the notice", |v| v.error.is_some());
    cx.run_until_parked();
    assert_eq!(rename_box(&view, cx), None);
    assert_eq!(question(&view, cx), None);
    assert_eq!(view.update(cx, |v, _| names(v)), ["alpha", "beta"]);
    assert_eq!(inside(&fs, ALPHA), ["a.txt"]);
}

/// An empty folder has nothing to move: it just goes, and Ctrl+Z says that can't be undone rather
/// than undoing what came before.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_empty_folder_merged_into_another_goes(cx: &mut TestAppContext) {
    let fs = two_folders(Vec::new(), vec![file("b.txt", 1)]);
    let (view, cx, shell) = show(cx, &fs);
    rename(cx, "home", "beta");
    wait_asked(&view, cx);
    cx.simulate_keystrokes("enter");
    wait_names(&view, cx, &["beta"]);
    assert_eq!(inside(&fs, BETA), ["b.txt"]);
    cx.simulate_keystrokes("ctrl-z");
    wait_until(cx, &view, "can't be undone", |v| {
        v.notice.text == Some(t!("undo.blocked").into_owned())
    });
    assert!(shell.undone.lock().is_empty());
}

/// The other folder is gone by the time the user agrees: the name is free, and the folder simply
/// gets it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_name_free_again_is_just_taken(cx: &mut TestAppContext) {
    let fs = two_folders(vec![file("a.txt", 1)], Vec::new());
    let (view, cx, shell) = show(cx, &fs);
    rename(cx, "home", "beta");
    wait_asked(&view, cx);
    fs.remove_dir(Path::new(BETA));
    cx.simulate_keystrokes("enter");
    wait_names(&view, cx, &["beta"]);
    assert_eq!(
        shell.ops(),
        [renamed("alpha", "beta"), renamed("alpha", "beta")]
    );
    assert!(shell.settled.lock().is_empty());
}
