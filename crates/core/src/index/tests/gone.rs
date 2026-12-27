// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of what changes in an installed index without a new one: items taken out, folders left
//! out or gone into again as the exclusions change, and a merge baking that in.

use std::sync::atomic::AtomicBool;

use super::*;

/// `C:\Users` with `docs\a.txt`, `docs\deep\b.txt`, `notes.txt`, and `vm` (a folder the build
/// skipped, with totals), installed (children table).
fn installed() -> Index {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let users = index.push(root, "Users", FLAG_DIR, 0, 0).unwrap();
    let docs = index.push(users, "docs", FLAG_DIR, 0, 0).unwrap();
    index.push(docs, "a.txt", 0, 100, 0).unwrap();
    let deep = index.push(docs, "deep", FLAG_DIR, 0, 0).unwrap();
    index.push(deep, "b.txt", 0, 20, 0).unwrap();
    index.push(users, "notes.txt", 0, 3, 0).unwrap();
    let vm = index
        .push(users, "vm", FLAG_DIR | FLAG_PRUNED, 0, 0)
        .unwrap();
    index.skipped_ids.push(vm);
    let mut words = [0u64; SKIPPED_WORDS];
    words[0] = 5000;
    words[2] = 2;
    for word in words {
        index.skipped.push(word);
    }
    index.index_children();
    index
}

fn names(index: &Index, query: &str, limit: usize) -> Vec<String> {
    index
        .find(&q(query), limit, true, 1)
        .into_iter()
        .map(|h| h.path.display().to_string())
        .collect()
}

fn under(index: &Index, dir: &str) -> (Vec<String>, Vec<String>) {
    let mut items = Vec::new();
    let tree = index
        .items_under(
            Path::new(dir),
            None,
            true,
            &AtomicBool::new(false),
            &mut |item| {
                items.push(item.rel.to_owned());
                std::ops::ControlFlow::Continue(())
            },
        )
        .unwrap();
    items.sort();
    (items, tree.unindexed)
}

/// A removed folder is taken out with what it held: searches skip it (so it takes no place
/// among the results), and so do the items under a folder and the count.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_removed_folder_is_taken_out_with_its_contents() {
    let index = installed();
    let docs = index.locate(Path::new(r"c:\users\DOCS")).unwrap();
    assert_eq!(index.forget_tree(docs), 4);
    assert_eq!(index.gone_count(), 4);
    assert_eq!(index.live_len(), index.len() - 4);
    assert!(index.locate(Path::new(r"C:\Users\docs\a.txt")).is_none());
    // One result asked for: the one still there, not a removed one.
    assert_eq!(names(&index, "txt", 1), [r"C:\Users\notes.txt"]);
    let (items, _) = under(&index, r"C:\Users");
    assert_eq!(items, ["notes.txt", "vm"]);
    assert!(
        index
            .items_under(
                Path::new(r"C:\Users\docs"),
                None,
                true,
                &AtomicBool::new(false),
                &mut |_| std::ops::ControlFlow::Continue(()),
            )
            .is_none()
    );
}

/// Excluding a folder takes out what is inside it, without a rebuild: the folder stays findable,
/// its totals (counted first) stand in for its contents in folder sizes, and a merge saves it as
/// a folder the build skipped. Saved and restored, it comes back the same.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_excluded_folder_is_left_out_without_a_rebuild() {
    let index = installed();
    let docs = index.locate(Path::new(r"C:\Users\docs")).unwrap();
    assert_eq!(index.leave_out(docs), 3);
    assert_eq!(names(&index, "a.txt", 10), Vec::<String>::new());
    assert_eq!(names(&index, "docs", 10), [r"C:\Users\docs"]);
    let (items, unindexed) = under(&index, r"C:\Users");
    assert_eq!(items, ["docs", "notes.txt", "vm"]);
    assert_eq!(unindexed, ["docs", "vm"]);
    let sizes = index
        .child_dir_sizes(Path::new(r"C:\Users"), None, &AtomicBool::new(false))
        .unwrap();
    let docs_size = sizes.iter().find(|c| c.name == "docs").unwrap();
    assert_eq!(docs_size.skipped.len(), 1);
    assert_eq!(docs_size.skipped[0].1.bytes, 120);
    assert_eq!(docs_size.skipped[0].1.files, 2);
    assert_eq!(docs_size.skipped[0].1.folders, 1);

    let saved = index.late_rules();
    assert_eq!(saved.left_out.len(), 1);
    let again = installed();
    again.restore_late_rules(&saved);
    assert_eq!(again.late_rules(), saved);
    assert_eq!(again.gone_count(), 3);

    let rules = BuildRules {
        excluded: vec![PathBuf::from(r"C:\Users\docs")],
        ..BuildRules::default()
    };
    let merged = index
        .merged(None, None, &rules, &AtomicBool::new(false))
        .unwrap()
        .index;
    assert_eq!(merged.len(), index.len() - 3);
    assert_eq!(merged.excluded_hash(), rules.fingerprint());
    let mut merged = merged;
    merged.index_children();
    let docs = merged.locate(Path::new(r"C:\Users\docs")).unwrap();
    assert!(!merged.goes_into(docs));
    assert_eq!(merged.skipped_usage(docs).map(|u| u.bytes), Some(120));
}

/// An index saved before the default exclusions is brought in line with them in one pass, by
/// the same rule a build goes by: Windows' folders are left out, a user's folder named like one
/// elsewhere isn't. Adding a rule back goes into its folders again.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_index_is_brought_in_line_with_other_rules() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let windows = index.push(root, "Windows", FLAG_DIR, 0, 0).unwrap();
    let sxs = index.push(windows, "WinSxS", FLAG_DIR, 0, 0).unwrap();
    index.push(sxs, "x86_a.dll", 0, 10, 0).unwrap();
    let work = index.push(root, "Work", FLAG_DIR, 0, 0).unwrap();
    let cache = index.push(work, "WinSxS", FLAG_DIR, 0, 0).unwrap();
    index.push(cache, "mine.txt", 0, 1, 0).unwrap();
    index.index_children();
    let known = KnownFolders {
        windows: Some(PathBuf::from(r"C:\Windows")),
        ..KnownFolders::default()
    };
    let with = BuildRules {
        defaults: DefaultExclusions::new(&known, &[]),
        ..BuildRules::default()
    };
    let without = BuildRules {
        defaults: DefaultExclusions::new(&known, &["winsxs".to_owned()]),
        ..BuildRules::default()
    };
    let cancel = AtomicBool::new(false);
    let aligned = index.align(&without, &with, &cancel).unwrap();
    assert_eq!(
        aligned.folders_left_out,
        [PathBuf::from(r"C:\Windows\WinSxS")]
    );
    assert_eq!(aligned.left_out, 1);
    assert!(aligned.taken_back.is_empty());
    assert!(names(&index, "x86_a", 10).is_empty());
    assert_eq!(names(&index, "mine.txt", 10), [r"C:\Work\WinSxS\mine.txt"]);
    // Again with the same rules: nothing to do.
    assert_eq!(
        index.align(&with, &with, &cancel).unwrap(),
        Aligned::default()
    );
    // The rule added back.
    let back = index.align(&with, &without, &cancel).unwrap();
    assert_eq!(back.taken_back, [PathBuf::from(r"C:\Windows\WinSxS")]);
    assert_eq!(back.taken_back_items, Some(1), "what it held when left out");
    assert!(index.goes_into(sxs));
}

/// A merge whose name pool would carry more than 1/16 of names no item uses makes it anew: those
/// go, each name stays once, and a new item shares the entry of a name there is.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_drops_the_names_no_item_uses() {
    // Each name once, as a build stores them (a merge drops the names no item uses; it doesn't
    // look for two entries of one name that items still use).
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        dedup: Some(hashbrown::HashTable::new()),
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let tmp = index.push(root, "tmp", FLAG_DIR, 0, 0).unwrap();
    for i in 0..100 {
        index
            .push(tmp, &format!("scratch-{i}.tmp"), 0, 1, 0)
            .unwrap();
    }
    let docs = index.push(root, "docs", FLAG_DIR, 0, 0).unwrap();
    index.push(docs, "keep.txt", 0, 1, 0).unwrap();
    index.push(root, "keep.txt", 0, 1, 0).unwrap();
    // Build-time only, as after a build.
    index.dedup = None;
    index.index_children();
    assert_eq!(index.forget_tree(tmp), 101);
    let before = index.name_bytes();
    let changes: Changes = vec![(
        PathBuf::from(r"C:\docs\notes.txt"),
        Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 1,
            modified: 0,
        }),
    )];
    let (index, delta) = with_changes(index, &changes);
    let merged = index
        .merged(
            Some(&delta),
            None,
            &BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .index;
    assert_eq!(merged.len(), 5);
    assert!(
        merged.name_bytes() * 4 < before,
        "{} of {before}",
        merged.name_bytes()
    );
    // `C:\`, `docs`, `keep.txt` (twice, one entry), `notes.txt`.
    assert_eq!(merged.name_count, 4);
    assert_eq!(names(&merged, "keep.txt", 10).len(), 2);
    assert_eq!(names(&merged, "notes.txt", 10), [r"C:\docs\notes.txt"]);
}

/// Adding back a folder the build skipped goes into it again: what is listed into the delta
/// below it is placed there by the next merge, which no longer saves it as skipped.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_added_back_is_gone_into_again() {
    let index = installed();
    let vm = index.locate(Path::new(r"C:\Users\vm")).unwrap();
    assert!(!index.goes_into(vm));
    assert!(index.take_back(vm));
    assert!(index.goes_into(vm));
    let changes: Changes = vec![(
        PathBuf::from(r"C:\Users\vm\disk.vhdx"),
        Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 7,
            modified: 0,
        }),
    )];
    let (index, delta) = with_changes(index, &changes);
    let merged = index
        .merged(
            Some(&delta),
            None,
            &BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(merged.unplaced.is_empty());
    let mut merged = merged.index;
    merged.index_children();
    let vm = merged.locate(Path::new(r"C:\Users\vm")).unwrap();
    assert!(merged.goes_into(vm));
    assert!(merged.skipped_usage(vm).is_none());
    assert_eq!(names(&merged, "disk.vhdx", 10), [r"C:\Users\vm\disk.vhdx"]);
}
