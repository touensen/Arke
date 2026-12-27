// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the delta over an installed index and of merging it into the index.

use super::*;
use crate::fake::FakeFs;
use crate::fs::Fs;

/// Items made and taken out again leave nothing once the delta is compacted.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_compacted_delta_gives_its_room_back() {
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 1,
        modified: 0,
    };
    let (_, mut delta) = with_changes(sample(), &[]);
    for i in 0..20_000 {
        let path = PathBuf::from(format!(r"C:\Users\me\out{i}.o"));
        delta.record(&path, Some(&seen));
        delta.record(&path, None);
    }
    delta.record(Path::new(r"C:\Users\me\later.txt"), Some(&seen));
    assert_eq!(delta.dead_len(), 20_000);
    let compact = delta.compacted();
    assert_eq!(compact.len(), 1);
    assert!(
        compact.heap_bytes() < delta.heap_bytes() / 4,
        "{} / {}",
        compact.heap_bytes(),
        delta.heap_bytes()
    );
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_delta_adds_and_removes_after_the_build() {
    let file = Some(Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 5,
        modified: 0,
    });
    let (index, mut delta) = with_changes(sample(), &[]);
    delta.record(Path::new(r"C:\Users\me\new-report.md"), file.as_ref());
    delta.record(Path::new(r"C:\Users\me\Documents\report.docx"), None);
    let found = paths(&find_with(&index, &delta, "report", 50, false));
    assert!(found.contains(&r"C:\Users\me\new-report.md".to_string()));
    assert!(!found.contains(&r"C:\Users\me\Documents\report.docx".to_string()));
    // Back again: no longer removed, and not duplicated.
    delta.record(
        Path::new(r"C:\Users\me\Documents\report.docx"),
        file.as_ref(),
    );
    let found = paths(&find_with(&index, &delta, "report", 50, false));
    assert_eq!(
        found
            .iter()
            .filter(|p| p.ends_with(r"Documents\report.docx"))
            .count(),
        1
    );
    // Folder gone: everything under it is gone.
    delta.record(Path::new(r"C:\Users\me\Pictures"), None);
    let found = paths(&find_with(&index, &delta, "cover", 50, false));
    assert!(found.is_empty(), "{found:?}");
    // The folder condition applies to new items too.
    let found = paths(&find_with(&index, &delta, r"me\new", 50, false));
    assert_eq!(found, [r"C:\Users\me\new-report.md"]);
    assert!(find_with(&index, &delta, r"docs\new", 50, false).is_empty());
}

/// Folding the delta into the index gives what a fresh walk would: new files and moved-in
/// folders appear, deleted files and folders (and everything below) go, changed files get
/// their new size, a case-only rename takes the new name. A change inside a folder the index
/// skips isn't recorded at all.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn merging_the_delta_matches_a_fresh_walk() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![file("a.txt"), file("b.txt"), file("Case.md")],
    );
    fs.insert_dir(r"C:\old\deep", vec![file("y.txt")]);
    fs.add_file(Path::new(r"C:\old"), "x.txt", 1);
    fs.insert_dir(r"C:\proj\node_modules", vec![file("lib.js")]);
    let walk = |fs: &FakeFs| {
        Index::build(
            fs,
            &[PathBuf::from(r"C:\")],
            2,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            true,
        )
    };
    let (base, mut delta) = with_changes(walk(&fs), &[]);
    // As the index service records a change: an item found under another spelling only in
    // letter case is the same item, renamed; under another name (a short one), the old one goes.
    let mut record = |path: &str, fs: &FakeFs| {
        let mut path = PathBuf::from(path);
        if let Some(listed) = fs.listed_name(&path) {
            let old = path.file_name().map(|n| n.to_string_lossy().into_owned());
            if !old.is_some_and(|old| eq_ignore_case(&old, &listed)) {
                delta.record(&path, None);
            }
            path.set_file_name(listed);
        }
        let seen = fs.stat(&path).ok().map(|e| Seen::of(&e));
        delta.record(&path, seen.as_ref())
    };
    // A file inside a folder recorded before the folder was deleted: gone with it.
    record(r"C:\old\deep\y.txt", &fs);
    fs.remove(Path::new(r"C:\"), "old");
    record(r"C:\old", &fs);
    fs.add_file(Path::new(r"C:\docs"), "c.txt", 7);
    record(r"C:\docs\c.txt", &fs);
    fs.remove(Path::new(r"C:\docs"), "a.txt");
    record(r"C:\docs\a.txt", &fs);
    fs.add_file(Path::new(r"C:\docs"), "b.txt", 99);
    record(r"C:\docs\b.txt", &fs);
    fs.remove(Path::new(r"C:\docs"), "Case.md");
    fs.add_file(Path::new(r"C:\docs"), "case.md", 1);
    record(r"C:\docs\Case.md", &fs);
    record(r"C:\docs\case.md", &fs);
    // Moved in: the folder and its contents (as record_tree does), deepest last.
    fs.insert_dir(r"C:\moved\sub", vec![file("deep-report.txt")]);
    fs.add_file(Path::new(r"C:\moved"), "report.txt", 3);
    for p in [
        r"C:\moved",
        r"C:\moved\report.txt",
        r"C:\moved\sub",
        r"C:\moved\sub\deep-report.txt",
    ] {
        record(p, &fs);
    }
    // Inside a folder the index skips: not recorded.
    fs.add_file(Path::new(r"C:\proj\node_modules"), "new.js", 1);
    assert_eq!(
        record(r"C:\proj\node_modules\new.js", &fs),
        Recorded::Nothing
    );

    let merged = base
        .merged(
            Some(&delta),
            None,
            &BuildRules {
                skip_build_dirs: true,
                ..BuildRules::default()
            },
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(merged.unplaced.is_empty(), "{:?}", merged.unplaced);
    let fresh = walk(&fs);
    assert_eq!(all_paths(&merged.index), all_paths(&fresh));
    let sizes = |index: &Index| {
        let mut v: Vec<(String, u64)> = (0..index.len())
            .map(|i| (index.path_of(i as u32).display().to_string(), index.size(i)))
            .collect();
        v.sort();
        v
    };
    assert_eq!(sizes(&merged.index), sizes(&fresh));
    assert!(merged.index.built_at > base.built_at, "sorts as newer");
    // Still searchable, and parents still come before children (folder sizes rely on it).
    assert_eq!(
        paths(&find(&merged.index, "deep-report", 5, false)),
        [r"C:\moved\sub\deep-report.txt"]
    );
    for (i, node) in merged.index.nodes.iter().enumerate() {
        assert!(node.parent() == NO_PARENT || (node.parent() as usize) < i);
    }
    // Round trip through the saved format.
    let mut bytes = Vec::new();
    merged.index.write_to(&mut bytes).unwrap();
    let back = Index::read_from(&mut bytes.as_slice()).unwrap();
    assert_eq!(all_paths(&back), all_paths(&fresh));
}

/// A merge goes by the bits taken when it started: a folder changed after that (taken out of
/// the main index, its copy only in a later delta) keeps what is inside it.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_merge_goes_by_the_bits_it_started_with() {
    let (index, delta) = with_changes(sample(), &[]);
    let bits = index.gone_bits();
    let mut later = delta.clone();
    later.record(
        Path::new(r"C:\Users\me\Documents"),
        Some(&Seen {
            is_dir: true,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 0,
            modified: 5,
        }),
    );
    let merged = index
        .merged(
            Some(&delta),
            Some(bits.as_slice()),
            &BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(
        paths(&find(&merged.index, "report.docx", 5, false)),
        [r"C:\Users\me\Documents\report.docx"]
    );
}
