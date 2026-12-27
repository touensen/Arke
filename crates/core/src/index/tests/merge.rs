// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the merge that writes the new index as it works it out ([`Index::merge_plan`]).

use std::collections::HashSet;
use std::io::Write;

use super::*;
use crate::index::persist::PIECE;

/// A small stream of numbers, the same every run (xorshift).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

fn seen(is_dir: bool, size: u64, modified: u64) -> Seen {
    Seen {
        is_dir,
        hidden: false,
        cloud: false,
        attrs: 0x20,
        size,
        modified,
    }
}

/// A random tree of `items` items under `C:\` (folders, files, a name many folders share, some
/// files of 4 GiB and more) and the paths of its items, whether each is a folder.
fn random_tree(rng: &mut Rng, items: usize) -> (Index, Vec<(PathBuf, bool)>) {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let mut folders = vec![(root, PathBuf::from(r"C:\"))];
    let mut shared = HashSet::new();
    let mut paths = Vec::new();
    for i in 0..items {
        let (parent, dir) = folders[rng.below(folders.len())].clone();
        let is_dir = rng.below(4) == 0;
        let name = if !is_dir && shared.insert(parent) {
            "shared.txt".to_owned()
        } else {
            format!("item{i}")
        };
        let size = match (is_dir, rng.below(20)) {
            (true, _) => 0,
            (false, 0) => 5 << 30,
            (false, n) => n as u64 * 100,
        };
        let flags = if is_dir { FLAG_DIR } else { 0 };
        let id = index
            .push(parent, &name, flags, size, 1_700_000_000 + i as u32)
            .unwrap();
        let path = dir.join(&name);
        if is_dir {
            folders.push((id, path.clone()));
        }
        paths.push((path, is_dir));
    }
    (index, paths)
}

/// `changes` random changes recorded over `index` as the index service records them: files
/// added (some in new folders), changed, renamed in letter case, removed, and folders removed.
fn random_changes(
    rng: &mut Rng,
    index: Index,
    paths: &[(PathBuf, bool)],
    changes: usize,
) -> (Arc<Index>, Delta) {
    let (index, mut delta) = with_changes(index, &[]);
    let folders: Vec<&PathBuf> = paths
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(p, _)| p)
        .collect();
    for k in 0..changes {
        let (path, is_dir) = &paths[rng.below(paths.len())];
        match rng.below(6) {
            0 => {
                delta.record_filling(path, None);
            }
            1 if !is_dir => {
                delta.record_filling(path, Some(&seen(false, (k as u64) << 33, 9)));
            }
            2 if !is_dir => {
                let upper =
                    path.with_file_name(path.file_name().unwrap().to_string_lossy().to_uppercase());
                delta.record_filling(&upper, Some(&seen(false, 3, 9)));
            }
            3 if !folders.is_empty() => {
                let dir = folders[rng.below(folders.len())].join(format!("new{k}"));
                delta.record_filling(&dir, Some(&seen(true, 0, 9)));
                delta.record_filling(&dir.join("shared.txt"), Some(&seen(false, 4, 9)));
            }
            _ => {
                let dir = path.parent().unwrap_or(path.as_path());
                delta.record_filling(&dir.join(format!("added{k}.log")), Some(&seen(false, 7, 9)));
            }
        }
    }
    (index, delta)
}

/// Every item of `index` in id order: its path, flags, parent, size, time and attributes.
fn items_of(index: &Index) -> Vec<(String, u8, u32, u64, u32, u8)> {
    (0..index.len())
        .map(|i| {
            let node = index.nodes[i];
            (
                index.path_of(i as u32).display().to_string(),
                node.flags(),
                node.parent(),
                index.size(i),
                index.mtimes[i],
                index.attrs[i],
            )
        })
        .collect()
}

/// The merge written as it is worked out gives the same index, item for item and id for id, as
/// the one the whole new index was made in memory for, on random trees with random changes;
/// with the name pool kept as it was and made anew.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_streamed_merge_is_the_merge_made_in_memory() {
    let cancel = AtomicBool::new(false);
    let mut pools = (false, false);
    for seed in 1..=24u64 {
        // A spread of starting states; never 0, where xorshift stays.
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (index, paths) = random_tree(&mut rng, 400);
        // Few changes keep the pool; many removals make it anew.
        let changes = if seed % 2 == 0 { 8 } else { 300 };
        let (main, delta) = random_changes(&mut rng, index, &paths, changes);
        let bits = main.gone_bits();
        let rules = BuildRules::default();
        let plan = main
            .merge_plan(Some(&delta), Some(&bits), &rules, &cancel)
            .unwrap();
        if plan.pool_made_anew() {
            pools.1 = true;
        } else {
            pools.0 = true;
        }
        let streamed = plan.in_memory(&cancel).unwrap();
        let reference = main
            .merged_in_memory(Some(&delta), Some(&bits), &rules)
            .unwrap();
        assert_eq!(
            plan.unplaced(),
            reference.unplaced.as_slice(),
            "seed {seed}"
        );
        assert_eq!(
            items_of(&streamed),
            items_of(&reference.index),
            "seed {seed}"
        );
        assert_eq!(streamed.built_at, reference.index.built_at);
        assert_eq!(
            &*streamed.skipped_ids, &*reference.index.skipped_ids,
            "seed {seed}"
        );
        assert_eq!(&*streamed.big_ids, &*reference.index.big_ids, "seed {seed}");
        // Searched the same: names the changes added, one many folders share, renamed ones.
        for query in ["shared.txt", "added", "SHARED", "item1", "new"] {
            assert_eq!(
                paths_sorted(&find(&streamed, query, 10_000, true)),
                paths_sorted(&find(&reference.index, query, 10_000, true)),
                "seed {seed}: {query}"
            );
        }
        // Round trip through the saved format.
        let mut bytes = Vec::new();
        streamed.write_to(&mut bytes).unwrap();
        let back = Index::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(items_of(&back), items_of(&streamed), "seed {seed}");
    }
    assert_eq!(
        pools,
        (true, true),
        "both ways of making the pool were tried"
    );
}

/// An index of two drives split into one per drive ([`Index::merge_plan_of_root`]): each has its
/// root, its journal position, its items and only its names, with the changes below it, and
/// reads back from its saved file as written.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_index_of_two_drives_splits_into_one_each() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\Users\me",
        vec![file("report.docx"), file("c-only.txt")],
    );
    fs.insert_dir(r"D:\data", vec![file("report.docx"), file("d-only.txt")]);
    let roots = [PathBuf::from(r"C:\"), PathBuf::from(r"D:\")];
    let cursor = |usn| Some(Cursor { journal: 1, usn });
    let both = Index::build(
        fs.as_ref(),
        &roots,
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    )
    .with_cursors(vec![cursor(10), cursor(20)]);
    let changes: Changes = vec![
        (PathBuf::from(r"D:\data\added.txt"), Some(seen(false, 5, 1))),
        (PathBuf::from(r"C:\Users\me\c-only.txt"), None),
    ];
    let (both, delta) = with_changes(both, &changes);
    let cancel = AtomicBool::new(false);
    let rules = BuildRules::default();
    let mut total = 0;
    for (r, root) in roots.iter().enumerate() {
        let plan = both
            .merge_plan_of_root(Some(&delta), None, &rules, &cancel, r)
            .unwrap();
        assert!(plan.unplaced().is_empty(), "{:?}", plan.unplaced());
        let one = plan.in_memory(&cancel).unwrap();
        assert_eq!(one.roots(), std::slice::from_ref(root));
        assert_eq!(one.cursor(0), cursor(10 * (i64::try_from(r).unwrap() + 1)));
        assert!(
            all_paths(&one)
                .iter()
                .all(|p| crate::path::is_within(Path::new(p), root)),
            "{:?}",
            all_paths(&one)
        );
        // Its own names only: the other drive's aren't in its pool.
        let other = if r == 0 { "d-only.txt" } else { "c-only.txt" };
        assert!(!one.names.contains(other));
        let mut bytes = Vec::new();
        one.write_to(&mut bytes).unwrap();
        assert_eq!(bytes.len(), one.file_len());
        let back = Index::read_from(&mut bytes.as_slice()).unwrap();
        assert_eq!(items_of(&back), items_of(&one));
        total += one.len();
    }
    assert_eq!(total, both.len() - 1 + 1, "one removed, one added");
    let merged = both.merged(Some(&delta), None, &rules, &cancel).unwrap();
    assert_eq!(merged.index.len(), total);
}

fn paths_sorted(hits: &[IndexHit]) -> Vec<String> {
    let mut out = paths(hits);
    out.sort();
    out
}

/// Counts what is written to it, and keeps nothing.
#[derive(Default)]
struct Counted {
    bytes: usize,
    writes: usize,
}

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes += buf.len();
        self.writes += 1;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A merge of a few changes into a large index holds a few bits per item and what the changes
/// take, never the new index: the merge made in memory held all of it. It writes exactly the
/// file it planned, in pieces.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_holds_bits_per_item_not_the_new_index() {
    let changes: Changes = (0..100)
        .map(|i| {
            (
                PathBuf::from(format!(r"C:\new_{i}.txt")),
                Some(seen(false, 1, 0)),
            )
        })
        .collect();
    let (main, delta) = with_changes(flat(400_000), &changes);
    let cancel = AtomicBool::new(false);
    let plan = main
        .merge_plan(Some(&delta), None, &BuildRules::default(), &cancel)
        .unwrap();
    let held = plan.heap_bytes();
    // A bit and its rank per item, a bit per 32 bytes of names, the changes, one buffer of a
    // piece.
    let bound = main.len() / 8
        + main.len() / 16
        + main.name_bytes() / 32
        + delta.heap_bytes()
        + PIECE
        + 64 * 1024;
    assert!(held <= bound, "{held} of at most {bound}");
    assert!(
        held * 8 < main.size_bytes(),
        "{held} bytes held for an index of {}",
        main.size_bytes()
    );
    // What the process allocates at its height, planning and writing, against the merge that
    // made the whole new index in memory (exact under nextest, one test per process).
    let (planned, streamed_peak) = crate::alloc_peak::during(|| {
        let plan = main
            .merge_plan(Some(&delta), None, &BuildRules::default(), &cancel)
            .unwrap();
        plan.write_to(&mut Counted::default(), &cancel).unwrap();
        plan.len()
    });
    let (in_memory, in_memory_peak) = crate::alloc_peak::during(|| {
        main.merged_in_memory(Some(&delta), None, &BuildRules::default())
            .unwrap()
    });
    assert_eq!(planned, in_memory.index.len());
    assert!(in_memory.index.heap_bytes() > main.size_bytes() / 2);
    assert!(
        streamed_peak <= bound,
        "{streamed_peak} bytes at the height, at most {bound}"
    );
    assert!(
        streamed_peak * 8 < in_memory_peak,
        "{streamed_peak} bytes at the height against {in_memory_peak} in memory"
    );
    let mut out = Counted::default();
    plan.write_to(&mut out, &cancel).unwrap();
    assert_eq!(out.bytes, plan.file_len());
    assert_eq!(plan.len(), main.len() + 100);
    // Columns go in pieces, not one write each.
    assert!(out.writes > 10, "{} writes", out.writes);
    // Stopped: no file of another length passes for a whole one.
    cancel.store(true, Ordering::Relaxed);
    let err = plan.write_to(&mut Counted::default(), &cancel).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
}
