// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the name pool and the node layout.

use super::*;
use crate::fake::FakeFs;
use crate::index::persist::{validate, validate_on};
use crate::index::search::char_mask;
use crate::index::storage::{MASK_BYTES, NAME_CHUNK, pool_entry, push_entry};

/// Identical names are stored once in the pool and paths stay correct.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn identical_names_are_stored_once() {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\", vec![dir("a"), dir("b")]);
    fs.insert_dir(r"C:\a", vec![file("index.js"), file("package.json")]);
    fs.insert_dir(
        r"C:\b",
        vec![file("index.js"), file("package.json"), file("other.txt")],
    );
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let unique = [r"C:\", "a", "b", "index.js", "package.json", "other.txt"];
    // Each one once, after its one-byte length.
    assert_eq!(
        index.names.len(),
        unique.iter().map(|s| entry_bytes(s)).sum::<usize>()
    );
    let mut hits = paths(&find(&index, "index.js", 10, false));
    hits.sort();
    assert_eq!(hits, [r"C:\a\index.js", r"C:\b\index.js"]);
}

#[test]
fn nodes_pack_the_parent_and_flags_into_eight_bytes() {
    let all = FLAG_DIR | FLAG_HIDDEN | FLAG_LINK | FLAG_PRUNED;
    let root = Node::new(NO_PARENT, 3, FLAG_DIR | FLAG_PRUNED);
    assert_eq!(
        (root.parent(), root.flags(), root.name),
        (NO_PARENT, FLAG_DIR | FLAG_PRUNED, 3)
    );
    let mut last = Node::new(PARENT_MASK - 1, u32::MAX, 0);
    assert_eq!((last.parent(), last.flags()), (PARENT_MASK - 1, 0));
    last.add_flags(FLAG_HIDDEN | FLAG_LINK);
    assert_eq!(
        (last.parent(), last.flags(), last.name),
        (PARENT_MASK - 1, FLAG_HIDDEN | FLAG_LINK, u32::MAX)
    );
    let first = Node::new(0, 0, all);
    assert_eq!((first.parent(), first.flags()), (0, all));
    assert_eq!(
        MAX_ITEMS, PARENT_MASK as usize,
        "ids stay below the root mark"
    );
}

/// Names go into the pool with their char mask and length (one byte up to 126 bytes, three
/// above), each entry starting on a multiple of 4.
#[test]
fn names_round_trip_through_the_pool() {
    let one_byte = "a".repeat(126);
    let three_bytes = "b".repeat(127);
    let longest_windows_name = "報".repeat(255);
    let longest = "c".repeat(NAME_MAX);
    let names = [
        "",
        "x",
        "季報告.pdf",
        one_byte.as_str(),
        three_bytes.as_str(),
        longest_windows_name.as_str(),
        longest.as_str(),
        "\u{1F600} emoji.txt",
        // Every bit of the mask, the top four (`.` `_` `-` space) included.
        "abcdefghijklmnopqrstuvwxyz 0._-é",
    ];
    let mut pool = Names::default();
    let mut starts = Vec::new();
    for name in names {
        starts.push(u32::try_from(pool.len()).unwrap());
        push_entry(&mut pool, name);
    }
    for (name, &at) in names.iter().zip(&starts) {
        assert_eq!(name_entry(&pool, at), Some(*name), "{}", name.len());
    }
    assert_eq!(
        pool.len(),
        names.iter().map(|n| entry_bytes(n)).sum::<usize>()
    );
    for (name, &at) in names.iter().zip(&starts) {
        let entry = pool_entry(&pool, at as usize).unwrap();
        assert_eq!(entry.mask, char_mask(name), "{name}");
        assert_eq!(entry.next % 4, 0);
    }
    assert_eq!(
        char_mask(names[8]),
        u32::MAX,
        "the last name sets every bit"
    );
    // Malformed entries are refused rather than misread.
    assert_eq!(name_entry(&pool, u32::try_from(pool.len()).unwrap()), None);
    assert_eq!(name_entry(&pool, starts[2] + 2), None, "inside a character");
    let mut cut = Names::default();
    push_entry(&mut cut, "abc");
    cut.truncate(3);
    assert_eq!(name_entry(&cut, 0), None, "cut short");

    // Too long for the pool: skipped, nothing stored.
    let mut index = flat(1);
    let before = (index.len(), index.name_bytes());
    assert_eq!(index.push(0, &"x".repeat(NAME_MAX + 1), 0, 0, 0), None);
    assert_eq!((index.len(), index.name_bytes()), before);
    assert!(index.push(0, &longest, 0, 0, 0).is_some());
}

/// The pool is split into pieces of NAME_CHUNK names; a failed listing that cuts the pool
/// back counts its names again, so later names still land in the right piece.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn name_marks_follow_the_pool() {
    let mut index = flat(3 * NAME_CHUNK as u32 + 5);
    assert_eq!(index.name_count, 3 * NAME_CHUNK + 6, "root and files");
    assert_eq!(index.name_marks.len(), 4);
    assert_eq!(index.name_marks[0], 0);
    let check = |index: &Index, marks: &[u32], count: usize| {
        validate_on(3, &index.nodes, index.names.as_bytes(), marks, count)
    };
    check(&index, &index.name_marks, index.name_count).unwrap();
    same_both_ways(&index, &q("report_0004"), false);

    // Cut back into the second piece.
    let cut = NAME_CHUNK + 10;
    let names_at_cut = index.nodes[cut].name as usize;
    index.truncate(cut, names_at_cut);
    assert_eq!((index.name_count, index.name_marks.len()), (cut, 2));
    for i in 0..NAME_CHUNK as u32 {
        index.push(0, &format!("again_{i:07}.txt"), 0, 1, 0);
    }
    assert_eq!(index.name_count, cut + NAME_CHUNK);
    assert_eq!(index.name_marks.len(), 3);
    check(&index, &index.name_marks, index.name_count).unwrap();
    for text in ["again_0001", "report_00041", "report", "zz"] {
        same_both_ways(&index, &q(text), false);
    }
    let hits = find(&index, "again_0004095", 5, false);
    assert_eq!(
        paths(&hits).first().map(String::as_str),
        Some(r"C:\again_0004095.txt")
    );

    // A mark off its entry, one missing or extra, or a wrong name count: refused.
    let marks = index.name_marks.to_vec();
    let mut moved = marks.clone();
    moved[1] += 4;
    assert!(check(&index, &moved, index.name_count).is_err(), "moved");
    assert!(
        check(&index, &marks[..2], index.name_count).is_err(),
        "missing"
    );
    let mut extra = marks.clone();
    extra.push(u32::try_from(index.names.len()).unwrap());
    assert!(check(&index, &extra, index.name_count).is_err(), "extra");
    assert!(
        check(&index, &marks, index.name_count + 1).is_err(),
        "count"
    );
    // A node pointing inside an entry: refused.
    let mut nodes = index.nodes.to_vec();
    nodes[1].name += 4;
    assert!(validate_on(3, &nodes, index.names.as_bytes(), &marks, index.name_count).is_err());
    assert!(validate(&[], b"", &[], 0).is_ok());
    // Not UTF-8 in a name: refused, whatever the threads.
    let mut pool = index.names.as_bytes().to_vec();
    pool[MASK_BYTES + 1] = 0xFF;
    for threads in [1, 3] {
        assert!(validate_on(threads, &index.nodes, &pool, &marks, index.name_count).is_err());
    }
}
