// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of what the index holds below a folder (`items_under`, `children_of`).

use std::sync::atomic::Ordering;

use super::*;
use crate::fake::FakeFs;

/// The items below a folder come with the changes seen since the build, and without hidden
/// ones (or what's inside hidden folders) unless asked for.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn items_under_a_folder_include_changes_and_leave_out_hidden_ones() {
    let fs = FakeFs::new();
    let hidden = |e: Entry| Entry {
        attributes: 0x2,
        ..e
    };
    fs.insert_dir(r"\\nas\s", vec![dir("docs"), dir("other")]);
    fs.insert_dir(
        r"\\nas\s\docs",
        vec![file("a.txt"), file("gone.txt"), hidden(dir(".cache"))],
    );
    fs.insert_dir(r"\\nas\s\docs\.cache", vec![file("c.bin")]);
    fs.insert_dir(r"\\nas\s\other", vec![file("x.txt")]);
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"\\nas\s")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 7,
        modified: 0,
    };
    let changes: Changes = vec![
        (PathBuf::from(r"\\nas\s\docs\gone.txt"), None),
        (PathBuf::from(r"\\nas\s\docs\new.txt"), Some(seen)),
        (PathBuf::from(r"\\nas\s\docs\a.txt"), Some(seen)),
    ];
    let (index, delta) = with_changes(index, &changes);
    let cancel = AtomicBool::new(false);
    let items = |show_hidden: bool| {
        let mut items: Vec<(String, u64)> = collect_under(
            &index,
            Path::new(r"\\nas\s\docs"),
            Some(&delta),
            show_hidden,
            &cancel,
        )
        .unwrap()
        .0
        .into_iter()
        .map(|(rel, entry)| (rel, entry.size))
        .collect();
        items.sort();
        items
    };
    let own = |list: &[(&str, u64)]| -> Vec<(String, u64)> {
        list.iter().map(|(p, s)| ((*p).to_owned(), *s)).collect()
    };
    assert_eq!(items(false), own(&[("a.txt", 7), ("new.txt", 7)]));
    assert_eq!(
        items(true),
        own(&[
            (".cache", 0),
            (r".cache\c.bin", 1),
            ("a.txt", 7),
            ("new.txt", 7)
        ])
    );
    assert!(
        collect_under(
            &index,
            Path::new(r"\\nas\elsewhere"),
            Some(&delta),
            true,
            &cancel
        )
        .is_none()
    );
}

/// Items come one at a time: the consumer can stop the pass, and a cancelled pass hands over
/// nothing more. A small folder in a large index only gets its own items.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn items_under_stream_and_stop_when_asked() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let big = index.push(root, "big", FLAG_DIR, 0, 0).unwrap();
    let small = index.push(root, "small", FLAG_DIR, 0, 0).unwrap();
    for i in 0..1000 {
        index.push(big, &format!("f{i}.txt"), 0, 1, 0);
    }
    index.push(small, "one.txt", 0, 1, 0);
    let sub = index.push(small, "sub", FLAG_DIR, 0, 0).unwrap();
    for i in 0..1000 {
        index.push(big, &format!("g{i}.txt"), 0, 1, 0);
    }
    index.push(sub, "two.txt", 0, 1, 0);
    let overlay: Option<&Delta> = None;
    let cancel = AtomicBool::new(false);
    let (mut items, unindexed) =
        collect_under(&index, Path::new(r"C:\small"), overlay, false, &cancel).unwrap();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let rels: Vec<&str> = items.iter().map(|(rel, _)| rel.as_str()).collect();
    assert_eq!(rels, ["one.txt", "sub", r"sub\two.txt"]);
    assert!(unindexed.is_empty());

    let mut seen = 0;
    let stopped = index.items_under(Path::new(r"C:\"), overlay, false, &cancel, &mut |_| {
        seen += 1;
        if seen == 10 {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    });
    assert!(stopped.is_none());
    assert_eq!(seen, 10, "nothing after the break");

    cancel.store(true, Ordering::Relaxed);
    assert!(collect_under(&index, Path::new(r"C:\"), overlay, false, &cancel).is_none());
}

/// What [`Index::items_under`] hands over below `dir`, sorted: each item's relative path with
/// what its entry says, and the folders the index doesn't enter.
fn under_sorted(
    index: &Index,
    dir: &str,
    delta: Option<&Delta>,
    show_hidden: bool,
) -> Option<Under<String>> {
    let mut items = Vec::new();
    let tree = index.items_under(
        Path::new(dir),
        delta,
        show_hidden,
        &AtomicBool::new(false),
        &mut |item| {
            let e = item.entry();
            let shown = format!(
                "{} {:?} {} {:?} {:#x}",
                e.name, e.kind, e.size, e.modified, e.attributes
            );
            items.push((item.rel.to_owned(), shown));
            std::ops::ControlFlow::Continue(())
        },
    )?;
    items.sort();
    let mut unindexed = tree.unindexed;
    unindexed.sort();
    Some((items, unindexed))
}

/// Two copies of `index` (through a save), the second with its children table.
fn with_and_without_table(index: &Index) -> (Index, Index) {
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    let plain = Index::read_from(&mut bytes.as_slice()).unwrap();
    let mut table = Index::read_from(&mut bytes.as_slice()).unwrap();
    table.index_children();
    assert!(table.has_children() && !plain.has_children());
    (plain, table)
}

/// The children table changes the cost, nothing else: below every folder of generated trees
/// (deep and shallow, hidden folders, links, build folders, snapshots), with and without
/// changes since the build, in any letter case, and after the changes are merged in, the
/// items and the folders not entered are the same through the table as through the full
/// pass.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "generates the trees and the changes, then compares every folder"
)]
fn items_under_through_the_table_equals_the_full_pass() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % u64::try_from(n).unwrap()).unwrap()
    };
    let hidden = |e: Entry| Entry {
        attributes: e.attributes | 0x2,
        ..e
    };
    for round in 0..12 {
        let fs = FakeFs::new();
        let root = format!(r"C:\r{round}");
        let mut queue = vec![root.clone()];
        let mut dirs = vec![root.clone()];
        let mut files = Vec::new();
        while let Some(folder) = queue.pop() {
            let depth = folder.matches('\\').count();
            let mut entries = Vec::new();
            for k in 0..next(7) {
                let entry = match next(9) {
                    0..=2 if depth < 6 => dir(&format!("d{k}")),
                    3 if depth < 6 => hidden(dir(&format!("h{k}"))),
                    4 => Entry::new(
                        &*format!("l{k}"),
                        EntryKind::Link { is_dir: true },
                        0,
                        None,
                        0,
                    ),
                    5 if k == 0 => dir("node_modules"),
                    5 if k == 1 => dir("#snapshot"),
                    6 => hidden(file(&format!("f{k}.txt"))),
                    _ => Entry {
                        size: u64::try_from(next(1000)).unwrap(),
                        attributes: [0, 0x1, 0x20, 0x4 | 0x20][next(4)],
                        ..file(&format!("F{k}.Txt"))
                    },
                };
                let path = format!(r"{folder}\{}", entry.name);
                if entry.kind == EntryKind::Dir {
                    queue.push(path.clone());
                    dirs.push(path);
                } else {
                    files.push(path);
                }
                entries.push(entry);
            }
            fs.insert_dir(&folder, entries);
        }
        let built = Index::build(
            fs.as_ref(),
            &[PathBuf::from(&root)],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        );
        let (plain, table) = with_and_without_table(&built);
        // Changes since: new items (some in new folders, some hidden), changed and removed ones.
        let mut overlay: Changes = Vec::new();
        let seen_as = |is_dir: bool, hidden: bool, size: u64| Seen {
            is_dir,
            hidden,
            cloud: false,
            attrs: if hidden { 2 } else { 8 },
            size,
            modified: 7,
        };
        for k in 0..next(8) {
            let d = &dirs[next(dirs.len())];
            match next(5) {
                0 => overlay.push((
                    PathBuf::from(format!(r"{d}\new{k}.txt")),
                    Some(seen_as(false, false, 3)),
                )),
                1 => {
                    overlay.push((
                        PathBuf::from(format!(r"{d}\nd{k}")),
                        Some(seen_as(true, k % 2 == 0, 0)),
                    ));
                    overlay.push((
                        PathBuf::from(format!(r"{d}\nd{k}\in.txt")),
                        Some(seen_as(false, false, 1)),
                    ));
                }
                2 if !files.is_empty() => {
                    let f = &files[next(files.len())];
                    overlay.push((PathBuf::from(f), Some(seen_as(false, false, 99))));
                }
                3 if !files.is_empty() => {
                    let f = &files[next(files.len())];
                    overlay.push((PathBuf::from(f), None));
                }
                _ if dirs.len() > 1 => {
                    let gone = &dirs[1 + next(dirs.len() - 1)];
                    overlay.push((PathBuf::from(gone), None));
                }
                _ => {}
            }
        }
        let mut asked = dirs.clone();
        asked.extend(dirs.iter().map(|d| d.to_uppercase()));
        asked.push(format!(r"{root}\missing"));
        asked.push(format!(r"{root}\node_modules"));
        for d in &asked {
            for show_hidden in [false, true] {
                assert_eq!(
                    under_sorted(&table, d, None, show_hidden),
                    under_sorted(&plain, d, None, show_hidden),
                    "round {round}, {d}, hidden shown: {show_hidden}"
                );
            }
        }
        // The changes recorded in a delta (the table needed), then merged in: what is below a
        // folder is the same either way, and built again after the merge.
        let (table, delta) = with_changes(table, &overlay);
        let rules = BuildRules {
            skip_build_dirs: true,
            ..BuildRules::default()
        };
        let cancel = AtomicBool::new(false);
        let merged = table
            .merged(Some(&delta), None, &rules, &cancel)
            .unwrap()
            .index;
        let (merged_plain, merged_table) = with_and_without_table(&merged);
        for d in &asked {
            for show_hidden in [false, true] {
                let merged_items = under_sorted(&merged_table, d, None, show_hidden);
                assert_eq!(
                    merged_items,
                    under_sorted(&merged_plain, d, None, show_hidden),
                    "merged, round {round}, {d}"
                );
                // A folder made since the build isn't in the index the delta is over: walked.
                if let Some(with_delta) = under_sorted(&table, d, Some(&delta), show_hidden) {
                    assert_eq!(
                        Some(with_delta),
                        merged_items,
                        "with the delta, round {round}, {d}, hidden shown: {show_hidden}"
                    );
                }
            }
        }
    }
}

/// Through the table a folder is found by going down from its root by name, under any of the
/// index's roots, and only its subtree is visited: the full pass would stop at its first
/// check of a cancel set before it starts, the table never gets that far for a small folder.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_found_through_the_table() {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![dir("deep"), file("top.txt")]);
    fs.insert_dir(r"C:\a\deep", vec![dir("deeper")]);
    fs.insert_dir(r"C:\a\deep\deeper", vec![file("x.txt"), file("y.txt")]);
    fs.insert_dir(r"D:\b", vec![dir("Shallow")]);
    fs.insert_dir(r"D:\b\Shallow", vec![file("z.txt")]);
    let built = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\a"), PathBuf::from(r"D:\b")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let (plain, table) = with_and_without_table(&built);
    let cancelled = AtomicBool::new(true);
    let names = |index: &Index, dir: &str| {
        let mut rels = Vec::new();
        index
            .items_under(Path::new(dir), None, false, &cancelled, &mut |item| {
                rels.push(item.rel.to_owned());
                std::ops::ControlFlow::Continue(())
            })
            .map(|_| {
                rels.sort();
                rels
            })
    };
    assert_eq!(
        names(&table, r"C:\A\DEEP"),
        Some(vec![
            "deeper".to_owned(),
            r"deeper\x.txt".to_owned(),
            r"deeper\y.txt".to_owned()
        ])
    );
    assert_eq!(
        names(&table, r"d:\b\shallow"),
        Some(vec!["z.txt".to_owned()])
    );
    assert_eq!(
        names(&table, r"C:\a\top.txt"),
        Some(Vec::new()),
        "a file has no children"
    );
    assert_eq!(names(&table, r"C:\a\gone"), None);
    assert_eq!(
        names(&plain, r"C:\a\deep"),
        None,
        "the pass checks the cancel first"
    );
}

/// Changes go where they belong: an item inside a hidden folder stays hidden with it, a file
/// replaced by a folder is a folder, and a folder gone since the build has nothing to list.
/// Folders the index doesn't enter (build folders here) are handed back to be walked;
/// snapshots aren't.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn items_under_follow_changes_and_name_what_is_not_indexed() {
    let fs = FakeFs::new();
    let hidden = Entry {
        attributes: 0x2,
        ..dir(".cache")
    };
    fs.insert_dir(
        r"\\nas\s",
        vec![
            dir("docs"),
            hidden,
            file("swap"),
            dir("node_modules"),
            dir("#snapshot"),
        ],
    );
    fs.insert_dir(r"\\nas\s\docs", vec![file("a.txt")]);
    fs.insert_dir(r"\\nas\s\.cache", vec![]);
    fs.insert_dir(r"\\nas\s\node_modules", vec![file("lib.js")]);
    fs.insert_dir(r"\\nas\s\#snapshot", vec![file("old.txt")]);
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"\\nas\s")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        true,
    );
    let seen = |is_dir: bool| Seen {
        is_dir,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 0,
        modified: 0,
    };
    let changes: Changes = vec![
        (PathBuf::from(r"\\nas\s\.cache\new.bin"), Some(seen(false))),
        (PathBuf::from(r"\\nas\s\swap"), Some(seen(true))),
    ];
    let (index, mut delta) = with_changes(index, &changes);
    let cancel = AtomicBool::new(false);
    let (items, unindexed) =
        collect_under(&index, Path::new(r"\\nas\s"), Some(&delta), false, &cancel).unwrap();
    let mut names: Vec<(String, EntryKind)> = items
        .iter()
        .map(|(rel, entry)| (rel.clone(), entry.kind))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ("#snapshot".to_owned(), EntryKind::Dir),
            ("docs".to_owned(), EntryKind::Dir),
            (r"docs\a.txt".to_owned(), EntryKind::File),
            ("node_modules".to_owned(), EntryKind::Dir),
            ("swap".to_owned(), EntryKind::Dir),
        ]
    );
    assert_eq!(unindexed, ["node_modules"]);
    delta.record(Path::new(r"\\nas\s\docs"), None);
    assert!(
        collect_under(
            &index,
            Path::new(r"\\nas\s\docs"),
            Some(&delta),
            false,
            &cancel
        )
        .is_none()
    );
}

/// The contents of several folders in one pass: names in any letter case find the folder,
/// nested folders and the root work, and folders the index lacks (or holds only as a file or
/// a link) are left out.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn children_of_finds_each_folder_once() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let users = index.push(root, "Users", FLAG_DIR, 0, 0).unwrap();
    let build = index.push(users, "build", FLAG_DIR, 0, 0).unwrap();
    index.push(build, "a.txt", 0, 1, 0).unwrap();
    let sub = index.push(build, "Sub", FLAG_DIR, 0, 0).unwrap();
    index.push(sub, "b.txt", 0, 1, 0).unwrap();
    index.push(users, "notes.txt", 0, 1, 0).unwrap();
    index
        .push(users, "link", FLAG_DIR | FLAG_LINK, 0, 0)
        .unwrap();
    let dirs = [
        PathBuf::from(r"C:\users\BUILD"),
        PathBuf::from(r"C:\Users\build\sub"),
        PathBuf::from(r"C:\"),
        PathBuf::from(r"C:\Users\missing"),
        PathBuf::from(r"C:\Users\notes.txt"),
        PathBuf::from(r"C:\Users\link"),
        PathBuf::from(r"D:\elsewhere"),
    ];
    let got = index.children_of(&dirs, &AtomicBool::new(false));
    let names = |d: &str| -> Option<Vec<(String, bool)>> {
        got.iter()
            .find(|(p, _)| p == Path::new(d))
            .map(|(_, c)| c.clone())
    };
    assert_eq!(
        names(r"C:\users\BUILD"),
        Some(vec![("a.txt".to_owned(), false), ("Sub".to_owned(), true)])
    );
    assert_eq!(
        names(r"C:\Users\build\sub"),
        Some(vec![("b.txt".to_owned(), false)])
    );
    assert_eq!(names(r"C:\"), Some(vec![("Users".to_owned(), true)]));
    assert_eq!(got.len(), 3, "{got:?}");
    // Through the children table (#2006): the same folders, without a pass over every node.
    index.index_children();
    assert_eq!(index.children_of(&dirs, &AtomicBool::new(false)), got);
}

/// The folders an index doesn't go into: hidden system folders, links, build folders; a path
/// inside one is found by the outermost, the folder itself and paths beside it aren't (#2009).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn pruned_folders_catch_what_is_inside_them() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    index
        .push(root, "$Extend", FLAG_DIR | FLAG_HIDDEN | FLAG_PRUNED, 0, 0)
        .unwrap();
    let users = index.push(root, "Users", FLAG_DIR, 0, 0).unwrap();
    index
        .push(users, "Link", FLAG_DIR | FLAG_LINK, 0, 0)
        .unwrap();
    let app = index.push(users, "app", FLAG_DIR, 0, 0).unwrap();
    index
        .push(app, "node_modules", FLAG_DIR | FLAG_PRUNED, 0, 0)
        .unwrap();
    // A cloud placeholder file has the pruned bit too, but isn't a folder.
    index.push(users, "cloud.docx", FLAG_CLOUD, 1, 0).unwrap();
    let pruned = index.pruned_folders();
    let of = |p: &str| pruned.folder_of(Path::new(p));
    assert_eq!(
        of(r"C:\$Extend\$Deleted\0001"),
        Some(PathBuf::from(r"c:\$extend"))
    );
    assert_eq!(
        of(r"C:\Users\APP\node_modules\x\y.js"),
        Some(PathBuf::from(r"c:\users\app\node_modules"))
    );
    assert_eq!(
        of(r"C:\Users\Link\x"),
        Some(PathBuf::from(r"c:\users\link"))
    );
    assert_eq!(of(r"C:\$Extend"), None, "the folder itself is recorded");
    assert_eq!(of(r"C:\Users\app\main.rs"), None);
    assert_eq!(of(r"C:\Users\cloud.docx\x"), None);
    assert_eq!(of(r"C:\Users\node_modules_old\x"), None);
    assert!(
        PrunedFolders::default()
            .folder_of(Path::new(r"C:\a\b"))
            .is_none()
    );
}

/// A folder of many children finds them by name through a table of its own, made once and
/// only for it: any letter case finds the first of that name, as a pass over them would, an
/// item taken out is passed over, and the delta finds and records a change there the same way.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_large_folder_finds_its_children_by_name() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let big = index.push(root, "big", FLAG_DIR, 0, 0).unwrap();
    let small = index.push(root, "small", FLAG_DIR, 0, 0).unwrap();
    index.push(small, "one.txt", 0, 1, 0).unwrap();
    for i in 0..20_000 {
        index.push(big, &format!("file-{i}.txt"), 0, 1, 0).unwrap();
    }
    // Two spellings of one name (a file system that tells letter case apart): the first listed
    // is found while it is there.
    let upper = index.push(big, "Twin.TXT", 0, 1, 0).unwrap();
    let lower = index.push(big, "twin.txt", 0, 1, 0).unwrap();
    index.index_children();
    let tables = |index: &Index| index.children.as_ref().unwrap().named.read().len();
    assert!(index.locate(Path::new(r"C:\SMALL\One.TXT")).is_some());
    assert_eq!(tables(&index), 0, "a small folder gets none");
    let id = index.locate(Path::new(r"c:\BIG\FILE-12345.txt")).unwrap();
    assert_eq!(index.path_of(id), PathBuf::from(r"C:\big\file-12345.txt"));
    assert_eq!(tables(&index), 1);
    assert_eq!(index.locate(Path::new(r"C:\big\TWIN.txt")), Some(upper));
    index.forget_one(upper);
    assert_eq!(index.locate(Path::new(r"C:\big\TWIN.txt")), Some(lower));
    assert!(index.locate(Path::new(r"C:\big\file-20000.txt")).is_none());

    let index = Arc::new(index);
    let mut delta = Delta::new(Arc::clone(&index));
    let item = index.locate(Path::new(r"C:\big\file-7.txt")).unwrap();
    assert_eq!(delta.find(Path::new(r"C:\big\FILE-7.TXT")), Some(item));
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 9,
        modified: 0,
    };
    delta.record(Path::new(r"C:\big\file-7.txt"), Some(&seen));
    assert_eq!(delta.look_now(item).map(|look| look.size), Some(9));
    assert_eq!(delta.find(Path::new(r"C:\big\file-7.txt")), Some(item));
    assert_eq!(tables(&index), 1, "kept, not made again");
}
