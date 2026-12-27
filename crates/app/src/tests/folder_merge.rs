// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: a folder pasted onto a folder of the same name merges into it, and only the files
//! of the same name inside are asked about (#713). What is there may be a junction or symlink to a
//! folder, which tools that share folders between programs make: it merges the same way.

use super::*;
use crate::explorer::Choice;
use crate::shell::{Landing, Placed, SettledOp};

fn dated(name: &str, size: u64, at: u64) -> Entry {
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
    Entry::new(name, EntryKind::File, size, Some(modified), 0)
}

fn folder(name: &str) -> Entry {
    Entry::new(name, EntryKind::Dir, 0, None, 0)
}

fn placed(source: &str, folder: &str, landing: Landing) -> Placed {
    Placed {
        source: PathBuf::from(source),
        folder: PathBuf::from(folder),
        landing,
    }
}

fn settled(shell: &FakeShell) -> Vec<SettledOp> {
    shell.settled.lock().clone()
}

fn rows(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<(String, bool, Choice)> {
    view.update(cx, |v, _| v.conflict_rows())
        .unwrap_or_default()
}

/// `C:\src\Skill` (`SKILL.md`, `new.md`, `refs\ref.md`) and `C:\dst\Skill` holding `inside`
/// and a `refs` folder with a file of its own. With `linked`, `C:\dst\Skill` is a junction to
/// `C:\store\Skill`, listed through it.
fn skills(mut inside: Vec<Entry>, linked: bool) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\src", vec![folder("Skill")]);
    fs.insert_dir(
        r"C:\src\Skill",
        vec![
            dated("SKILL.md", 2, 2_000),
            dated("new.md", 1, 1_000),
            folder("refs"),
        ],
    );
    fs.insert_dir(r"C:\src\Skill\refs", vec![dated("ref.md", 1, 1_000)]);
    let there = if linked {
        Entry::new(
            "Skill",
            EntryKind::Link { is_dir: true },
            0,
            Some(SystemTime::UNIX_EPOCH + Duration::from_mins(50)),
            0,
        )
    } else {
        folder("Skill")
    };
    fs.insert_dir(r"C:\dst", vec![there]);
    inside.push(folder("refs"));
    fs.insert_dir(r"C:\dst\Skill", inside);
    fs.insert_dir(r"C:\dst\Skill\refs", vec![dated("other.md", 1, 1_000)]);
    if linked {
        fs.insert_link(r"C:\dst\Skill", r"C:\store\Skill");
    }
    fs
}

/// Cuts `C:\src\Skill` and pastes it into `C:\dst`.
fn paste_skill(
    cx: &mut TestAppContext,
    fs: Arc<FakeFs>,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let shell = Arc::new(FakeShell::default());
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\src\Skill")],
            cut: true,
        },
        1,
    ));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\dst");
    wait_until(cx, &view, "load", loaded(r"C:\dst"));
    cx.simulate_keystrokes("ctrl-v");
    (view, cx, shell)
}

/// The folder merges without a row of its own: only the file of the same name inside is asked
/// about, it can be replaced, and every other item goes into the folder it merges with. The
/// folders it was moved out of are removed afterwards when empty.
fn merges_and_asks_only_inside(cx: &mut TestAppContext, linked: bool) {
    let fs = skills(vec![dated("SKILL.md", 1, 1_000)], linked);
    let (view, cx, shell) = paste_skill(cx, fs);
    wait_until(cx, &view, "asks", |v| v.conflict_rows().is_some());
    assert_eq!(
        rows(&view, cx),
        [(r"Skill\SKILL.md".to_owned(), true, Choice::KeepBoth)],
        "no row for the folder itself"
    );
    let (_, body, _) = view.update(cx, |v, _| v.conflict_text()).unwrap();
    assert!(body.contains(&*t!("conflict.merged")), "{body}");

    cx.simulate_keystrokes("2 enter");
    wait_until(cx, &view, "pasted", |v| {
        v.running.count() == 0 && !shell.settled.lock().is_empty()
    });
    let [op] = settled(&shell).try_into().unwrap();
    assert!(op.is_move());
    assert_eq!(
        op.items,
        [
            placed(r"C:\src\Skill\new.md", r"C:\dst\Skill", Landing::Free),
            placed(
                r"C:\src\Skill\refs\ref.md",
                r"C:\dst\Skill\refs",
                Landing::Free
            ),
            placed(r"C:\src\Skill\SKILL.md", r"C:\dst\Skill", Landing::Replaces),
        ]
    );
    assert_eq!(op.replaced.len(), 1, "only the file the user chose");
    assert_eq!(op.replaced[0].path, Path::new(r"C:\dst\Skill\SKILL.md"));
    assert_eq!(
        op.emptied,
        [
            PathBuf::from(r"C:\src\Skill\refs"),
            PathBuf::from(r"C:\src\Skill")
        ]
    );
    assert!(shell.unsettled.lock().is_empty());
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_pasted_onto_its_name_merges_and_asks_only_inside(cx: &mut TestAppContext) {
    merges_and_asks_only_inside(cx, false);
}

/// The case of #713: what has the name is a junction to a folder. It used to be a row of its own
/// with Replace greyed out.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_pasted_onto_a_link_to_a_folder_merges_into_it(cx: &mut TestAppContext) {
    merges_and_asks_only_inside(cx, true);
}

/// With no file of the same name inside, nothing is asked: the folder merges and every item goes
/// under its own name.
fn nothing_to_ask(cx: &mut TestAppContext, linked: bool) {
    let fs = skills(vec![dated("old.md", 1, 1_000)], linked);
    let (view, cx, shell) = paste_skill(cx, fs);
    wait_until(cx, &view, "pasted or asked", |v| {
        v.conflict_rows().is_some() || (v.running.count() == 0 && !shell.settled.lock().is_empty())
    });
    assert!(
        view.update(cx, |v, _| v.conflict_rows().is_none()),
        "nothing is asked"
    );
    let [op] = settled(&shell).try_into().unwrap();
    assert!(op.items.iter().all(|p| p.landing == Landing::Free));
    assert_eq!(
        op.items,
        [
            placed(r"C:\src\Skill\new.md", r"C:\dst\Skill", Landing::Free),
            placed(
                r"C:\src\Skill\refs\ref.md",
                r"C:\dst\Skill\refs",
                Landing::Free
            ),
            placed(r"C:\src\Skill\SKILL.md", r"C:\dst\Skill", Landing::Free),
        ]
    );
    assert!(op.replaced.is_empty());
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_without_conflicts_inside_asks_nothing(cx: &mut TestAppContext) {
    nothing_to_ask(cx, false);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_into_a_link_without_conflicts_inside_asks_nothing(cx: &mut TestAppContext) {
    nothing_to_ask(cx, true);
}
