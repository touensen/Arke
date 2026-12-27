// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: renaming in search results (#2295, `explorer/search_rename.rs`). The box is the
//! list's; a hit renamed stays listed where it was, also when its new name no longer matches,
//! until something else is searched for.

use super::*;

/// `C:\s` with hits for "plan" in it and two folders below, searched, and sorted by name:
/// `a\plan one.txt`, `b\plan three.txt`, `plan two.txt`.
fn search(
    cx: &mut TestAppContext,
) -> (
    Entity<Explorer>,
    &mut VisualTestContext,
    Arc<FakeFs>,
    Arc<FakeShell>,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![dir("a"), dir("b"), file("plan two.txt", 1)]);
    fs.insert_dir(
        r"C:\s\a",
        vec![file("plan one.txt", 1), file("done.txt", 1)],
    );
    fs.insert_dir(r"C:\s\b", vec![file("plan three.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    *shell.disk.lock() = Some(Arc::clone(&fs));
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("plan");
    wait_until(cx, &view, "results", |v| final_hits(v).len() == 3);
    view.update(cx, |v, cx| {
        v.click_search_header(arke_core::SearchColumn::Name, cx);
    });
    cx.run_until_parked();
    assert_eq!(hits(&view, cx), [ONE, THREE, TWO]);
    (view, cx, fs, shell)
}

const ONE: &str = r"a\plan one.txt";
const THREE: &str = r"b\plan three.txt";
const TWO: &str = "plan two.txt";

fn on_disk(fs: &Arc<FakeFs>, path: &'static str) -> bool {
    use arke_core::Fs as _;
    // Not on the UI thread.
    let fs = Arc::clone(fs);
    std::thread::spawn(move || fs.stat(Path::new(path)).is_ok())
        .join()
        .unwrap()
}

fn hits(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| final_hits(v))
}

fn selected(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.update(cx, |v, _| {
        let hits = v.selected_hits();
        hits.iter().map(|(_, hit)| hit.rel.to_string()).collect()
    })
}

/// Selects hit `ix`, as a click on it does.
fn select(view: &Entity<Explorer>, cx: &mut VisualTestContext, ix: usize) {
    let at = cx
        .debug_bounds(["row-0", "row-1", "row-2"][ix])
        .expect("drawn")
        .center();
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.search.cursor == Some(ix)));
}

/// F2 on what is selected, `name` typed over the name, Enter.
fn rename(cx: &mut VisualTestContext, name: &str) {
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input(name);
    cx.simulate_keystrokes("enter");
}

/// The hit is renamed in its own folder and stays where it is, selected, though it no longer
/// matches; the results coming again don't take it away, Ctrl+Z gives it its name back, and a new
/// search is a new search.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_renamed_hit_stays_where_it_is(cx: &mut TestAppContext) {
    let (view, cx, fs, shell) = search(cx);
    select(&view, cx, 1);
    cx.simulate_keystrokes("f2");
    assert_eq!(renaming(&view, cx).as_deref(), Some(THREE));
    assert!(cx.debug_bounds("rename-box").is_some(), "drawn in its row");
    cx.simulate_keystrokes("escape");

    rename(cx, "idea.txt");
    wait_until(cx, &view, "renamed", |v| {
        final_hits(v) == [ONE, r"b\idea.txt", TWO]
    });
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\s\b\plan three.txt"),
            new_name: "idea.txt".into(),
        }]
    );
    assert_eq!(selected(&view, cx), [r"b\idea.txt"]);
    let path = view.update(cx, |v, _| v.selected_hits()[0].0.clone());
    assert_eq!(path, PathBuf::from(r"C:\s\b\idea.txt"));

    // The walk's results again: it knows the old name only.
    view.update(cx, |v, cx| {
        let mut again = v.search.results.clone().unwrap();
        let old = |rel: &str| {
            Arc::new(arke_core::SearchHit {
                rel: rel.into(),
                entry: file(arke_core::tree::leaf(rel), 1),
                snippet: None,
            })
        };
        again.hits = Arc::new([ONE, TWO, THREE].map(old).to_vec());
        again.matched = 3;
        v.handle_search(again, cx);
    });
    cx.run_until_parked();
    let mut listed = hits(&view, cx);
    listed.sort();
    assert_eq!(listed, [ONE, r"b\idea.txt", TWO]);
    assert_eq!(selected(&view, cx), [r"b\idea.txt"]);

    cx.simulate_keystrokes("ctrl-z");
    wait_until(cx, &view, "undone", |v| {
        final_hits(v).contains(&THREE.to_owned())
    });
    assert_eq!(hits(&view, cx).len(), 3);
    assert!(on_disk(&fs, r"C:\s\b\plan three.txt"));

    // Renamed again, and then its new name is searched for: it is found by it.
    rename(cx, "idea.txt");
    wait_until(cx, &view, "renamed again", |v| {
        final_hits(v).contains(&r"b\idea.txt".to_owned())
    });
    cx.dispatch_action(FocusSearch);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("two");
    wait_until(cx, &view, "another search", |v| final_hits(v) == [TWO]);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("idea");
    wait_until(cx, &view, "by its new name", |v| {
        final_hits(v) == [r"b\idea.txt"]
    });
}

/// Several hits are renamed in one go, each in its own folder, with one undo.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn several_hits_are_renamed_together(cx: &mut TestAppContext) {
    let (view, cx, fs, shell) = search(cx);
    select(&view, cx, 0);
    cx.simulate_keystrokes("ctrl-a");
    rename(cx, "idea.txt");
    wait_until(cx, &view, "renamed", |v| {
        final_hits(v) == [r"a\idea (1).txt", r"b\idea (2).txt", "idea (3).txt"]
    });
    let op = shell.ops().pop().expect("ran");
    assert!(matches!(op, FileOp::RenameMany { items } if items.len() == 3));
    assert_eq!(selected(&view, cx).len(), 3);
    assert!(on_disk(&fs, r"C:\s\a\idea (1).txt"));
}

/// #2837: also when they were all selected before any hit was gone to.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn all_hits_selected_first_thing_are_renamed(cx: &mut TestAppContext) {
    let (view, cx, _fs, _shell) = search(cx);
    select(&view, cx, 1);
    view.update(cx, |v, _| v.search.cursor = None);
    cx.simulate_keystrokes("ctrl-a f2");
    view.update(cx, |v, _| {
        let renaming = v.renaming.as_ref().expect("the box is open");
        assert_eq!(&*renaming.name, ONE);
        assert_eq!(renaming.batch.len(), 3);
    });
}

/// A name taken in the hit's folder is asked about as in a folder; "no" brings the box back.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_taken_name_is_asked_about(cx: &mut TestAppContext) {
    let (view, cx, _fs, _shell) = search(cx);
    select(&view, cx, 0);
    rename(cx, "done.txt");
    wait_until(cx, &view, "a question", |v| v.confirm_title().is_some());
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "the box again", |v| v.renaming.is_some());
    assert_eq!(renaming(&view, cx).as_deref(), Some(ONE));
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "asked again", |v| v.confirm_title().is_some());
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "numbered", |v| {
        final_hits(v) == [r"a\done (2).txt", THREE, TWO]
    });
    assert_eq!(selected(&view, cx), [r"a\done (2).txt"]);
}

/// A folder renamed among the hits takes the hits in it along.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn hits_in_a_renamed_folder_go_along(cx: &mut TestAppContext) {
    let (view, cx, fs, _shell) = search(cx);
    fs.rename_dir(Path::new(r"C:\s\a"), Path::new(r"C:\s\z"));
    let pair = [(PathBuf::from(r"C:\s\a"), PathBuf::from(r"C:\s\z"))];
    cx.update(|_, cx| cx.defer(move |cx| crate::workspace::follow_own_renames(&pair, cx)));
    cx.run_until_parked();
    assert_eq!(hits(&view, cx), [r"z\plan one.txt", THREE, TWO]);
}
