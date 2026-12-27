// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of folder sizes summed from the index.

use std::sync::atomic::Ordering;

use super::*;
use crate::fake::FakeFs;
use crate::journal::Journal;

fn sized(name: &str, size: u64) -> Entry {
    Entry::new(name, EntryKind::File, size, None, 0)
}

/// A tree with every kind of thing the size rules care about.
fn size_tree() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![
            dir("app"),
            dir("docs"),
            dir("$Recycle.Bin"),
            sized("top.txt", 5),
            Entry::new("jdocs", EntryKind::Link { is_dir: true }, 0, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\w\app",
        vec![
            sized("Cargo.toml", 10),
            dir("src"),
            dir("target"),
            dir("node_modules"),
            // A file symlink: links never count.
            Entry::new("link.txt", EntryKind::Link { is_dir: false }, 0, None, 0),
            // Hidden + system folder: not indexed, still counted by a walk.
            Entry::new("sys", EntryKind::Dir, 0, None, 0x6),
        ],
    );
    fs.insert_dir(
        r"C:\w\app\src",
        vec![sized("main.rs", 100), sized("lib.rs", 200)],
    );
    fs.insert_dir(r"C:\w\app\target", vec![sized("app.exe", 1000)]);
    fs.insert_dir(r"C:\w\app\node_modules", vec![sized("x.js", 3000)]);
    fs.insert_dir(r"C:\w\app\sys", vec![sized("s.bin", 7)]);
    fs.insert_dir(r"C:\w\docs", vec![sized("a.pdf", 50), dir("old")]);
    fs.insert_dir(r"C:\w\docs\old", vec![sized("b.pdf", 60)]);
    fs.insert_dir(r"C:\w\$Recycle.Bin", vec![sized("gone", 9)]);
    fs
}

fn walked(fs: &FakeFs, path: &str) -> u64 {
    crate::dirsize::dir_size(fs, Path::new(path), &AtomicBool::new(false))
        .unwrap()
        .bytes
}

/// Index sums plus walking what it reports unindexed: same as walking everything.
fn from_index(
    index: &Index,
    fs: &FakeFs,
    dir: &str,
    delta: Option<&Delta>,
) -> Vec<(String, u64, u64)> {
    let cancel = AtomicBool::new(false);
    let mut out: Vec<(String, u64, u64)> = index
        .child_dir_sizes(Path::new(dir), delta, &cancel)
        .unwrap()
        .into_iter()
        .map(|c| {
            let mut size = c.size;
            for u in &c.unindexed {
                let w = crate::dirsize::dir_size(fs, u, &cancel).unwrap();
                size.bytes += w.bytes;
                size.files += w.files;
            }
            (c.name, size.bytes, size.files)
        })
        .collect();
    out.sort();
    out
}

/// The Properties count from the index (totals, categories, space on disk, folders, each
/// folder inside), with the folders it skips walked: the same as walking everything.
#[test]
fn usage_from_the_index_matches_a_walk() {
    let fs = size_tree();
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\w")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        true,
    );
    let cancel = AtomicBool::new(false);
    let cluster = 4096;
    let (direct, children) = index
        .usage_below(Path::new(r"C:\w"), None, cluster, &cancel)
        .unwrap();
    let mut total = direct;
    let mut sizes: Vec<(String, u64)> = Vec::new();
    // All the unindexed folders of all the children in one pass.
    let roots: Vec<(PathBuf, usize)> = children
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.unindexed.iter().map(move |u| (u.clone(), i)))
        .collect();
    let walked = crate::dirsize::usage_of_many(
        fs.as_ref(),
        roots,
        children.len(),
        cluster,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    for (child, more) in children.into_iter().zip(walked) {
        let mut usage = child.usage;
        usage += more;
        total += usage;
        sizes.push((child.name, usage.bytes));
    }
    sizes.sort();
    let walk = crate::dirsize::usage(
        fs.as_ref(),
        Path::new(r"C:\w"),
        cluster,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(total, walk.usage, "totals, categories, on disk and folders");
    let mut walked: Vec<(String, u64)> = walk
        .children
        .iter()
        .map(|(p, bytes)| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                *bytes,
            )
        })
        .collect();
    walked.sort();
    assert_eq!(sizes, walked, "each folder inside");
}

/// Files added or changed right in the folder after the build (a fresh download) count: the
/// index's old copy of a changed one is left out, the new size goes in.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn usage_from_the_index_counts_files_changed_since_the_build() {
    let fs = size_tree();
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\w")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        true,
    );
    let seen = |size| Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size,
        modified: 0,
    };
    let changes: Changes = vec![
        (PathBuf::from(r"C:\w\download.iso"), Some(seen(2_000))),
        (PathBuf::from(r"C:\w\top.txt"), Some(seen(50))),
    ];
    let (index, delta) = with_changes(index, &changes);
    let cancel = AtomicBool::new(false);
    let (direct, _) = index
        .usage_below(Path::new(r"C:\w"), Some(&delta), 4096, &cancel)
        .unwrap();
    assert_eq!(direct.files, 2, "top.txt once, plus the download");
    assert_eq!(direct.bytes, 2_050);
}

/// A tree with build folders (one inside another, one with a hidden system folder the
/// listing doesn't go into) and an excluded folder, for the totals of skipped folders.
fn skipped_tree() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\w",
        vec![dir("app"), dir("docs"), dir("vm"), sized("top.txt", 5)],
    );
    fs.insert_dir(
        r"C:\w\app",
        vec![
            sized("Cargo.toml", 10),
            dir("src"),
            dir("target"),
            dir("node_modules"),
            Entry::new("sys", EntryKind::Dir, 0, None, 0x6),
        ],
    );
    fs.insert_dir(r"C:\w\app\src", vec![sized("main.rs", 100)]);
    fs.insert_dir(
        r"C:\w\app\target",
        vec![
            sized("app.exe", 1000),
            dir("debug"),
            Entry::new("locked", EntryKind::Dir, 0, None, 0x6),
        ],
    );
    fs.insert_dir(r"C:\w\app\target\debug", vec![sized("app.pdb", 4000)]);
    fs.insert_dir(r"C:\w\app\target\locked", vec![sized("l.bin", 11)]);
    fs.insert_dir(
        r"C:\w\app\node_modules",
        vec![sized("x.js", 3000), dir("lodash")],
    );
    fs.insert_dir(
        r"C:\w\app\node_modules\lodash",
        vec![sized("l.js", 20), dir("node_modules")],
    );
    fs.insert_dir(
        r"C:\w\app\node_modules\lodash\node_modules",
        vec![sized("n.js", 7)],
    );
    fs.insert_dir(r"C:\w\app\sys", vec![sized("s.bin", 7)]);
    fs.insert_dir(r"C:\w\docs", vec![sized("a.pdf", 50)]);
    fs.insert_dir(r"C:\w\vm", vec![sized("disk.vhdx", 5 << 32), dir("snap")]);
    fs.insert_dir(r"C:\w\vm\snap", vec![sized("s.avhdx", 300)]);
    fs
}

/// The index built from a listing of [`skipped_tree`], skipping build folders and `vm`.
fn listed_skipping(fs: &FakeFs) -> Index {
    let journal = crate::journal::FakeJournal::new(1);
    journal.set_listing_from(fs, r"C:\w");
    let list = move |root: &Path, sink: ListSink| journal.list(root, sink);
    Index::build_listed(
        fs,
        &[PathBuf::from(r"C:\w")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        &BuildRules {
            skip_build_dirs: true,
            excluded: vec![PathBuf::from(r"C:\w\vm")],
            ..BuildRules::default()
        },
        &list,
    )
}

/// A count from the index (what the walk counts of each child added: the folders it has no
/// contents for walked, its skipped folders' totals) and the folders walked.
fn counted(
    index: &Index,
    fs: &FakeFs,
    delta: Option<&Delta>,
) -> (crate::dirsize::Usage, Vec<String>) {
    let cancel = AtomicBool::new(false);
    let (mut total, children) = index
        .usage_below(Path::new(r"C:\w"), delta, SKIPPED_CLUSTER, &cancel)
        .unwrap();
    let mut walked = Vec::new();
    for child in children {
        total += child.usage;
        for (_, usage) in &child.skipped {
            total += *usage;
        }
        for path in &child.unindexed {
            let space =
                crate::dirsize::usage(fs, path, SKIPPED_CLUSTER, &cancel, &mut |_| {}).unwrap();
            total += space.usage;
            walked.push(path.display().to_string());
        }
    }
    walked.sort();
    (total, walked)
}

/// A whole-volume listing has the contents of the folders the rules skip: the index counts
/// them while it's built (build folders, one inside another, an exclusion), so a count walks
/// only what the listing doesn't go into (a hidden system folder, and the build folder that
/// has one) and gets what walking everything gets. The totals survive saving, mapping and
/// folding changes in; an index built by walking has none.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn skipped_folders_are_counted_from_the_listing() {
    let fs = skipped_tree();
    let index = listed_skipping(&fs);
    assert!(
        !all_paths(&index).iter().any(|p| p.ends_with("x.js")),
        "build folders' contents aren't indexed"
    );
    let cancel = AtomicBool::new(false);
    let walk = |fs: &FakeFs| {
        crate::dirsize::usage(
            fs,
            Path::new(r"C:\w"),
            SKIPPED_CLUSTER,
            &cancel,
            &mut |_| {},
        )
        .unwrap()
        .usage
    };
    let want_walked = [r"C:\w\app\sys", r"C:\w\app\target"];
    let (total, walked) = counted(&index, &fs, None);
    assert_eq!(total, walk(&fs), "totals, categories, on disk, folders");
    assert_eq!(walked, want_walked);
    let mut skipped: Vec<String> = index
        .skipped_ids
        .iter()
        .filter(|&&id| index.skipped_usage(id).is_some())
        .map(|&id| index.path_of(id).display().to_string())
        .collect();
    skipped.sort();
    assert_eq!(skipped, [r"C:\w\app\node_modules", r"C:\w\vm"]);

    // Saved, read back and mapped.
    let dir = std::env::temp_dir().join(format!("arke-index-skipped-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
    let mapped = Index::open(&path).unwrap();
    for again in [&copied, &mapped] {
        assert_eq!(
            counted(again, &fs, None),
            (total, want_walked.map(String::from).to_vec())
        );
    }
    drop(mapped);
    let _ = std::fs::remove_dir_all(&dir);

    // A file added after the build, folded in: the totals stay with their folders.
    fs.add_file(Path::new(r"C:\w\docs"), "new.pdf", 70);
    let changes: Changes = vec![(
        PathBuf::from(r"C:\w\docs\new.pdf"),
        Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 70,
            modified: 0,
        }),
    )];
    let (index, delta) = with_changes(index, &changes);
    let merged = index
        .merged(Some(&delta), None, &BuildRules::default(), &cancel)
        .unwrap()
        .index;
    let (total, walked) = counted(&merged, &fs, None);
    assert_eq!(total, walk(&fs));
    assert_eq!(walked, want_walked);

    // Built by walking: nothing counted, the skipped folders are walked.
    let walked_index = Index::build_listed(
        fs.as_ref(),
        &[PathBuf::from(r"C:\w")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        &BuildRules {
            skip_build_dirs: true,
            excluded: vec![PathBuf::from(r"C:\w\vm")],
            ..BuildRules::default()
        },
        &|_, _| Err(io::ErrorKind::Unsupported.into()),
    );
    assert!(walked_index.skipped_ids.is_empty());
    let (total, walked) = counted(&walked_index, &fs, None);
    assert_eq!(total, walk(&fs));
    assert_eq!(
        walked,
        [
            r"C:\w\app\node_modules",
            r"C:\w\app\sys",
            r"C:\w\app\target",
            r"C:\w\vm"
        ]
    );
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folder_sizes_from_the_index_match_a_walk() {
    let fs = size_tree();
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\w")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        true,
    );
    let none: Option<&Delta> = None;
    let sizes = from_index(&index, &fs, r"C:\w", none);
    assert_eq!(
        sizes,
        [
            ("$Recycle.Bin".to_string(), 9, 1),
            ("app".to_string(), 4317, 6),
            ("docs".to_string(), 110, 2),
        ],
        "the junction is skipped, as by the walker"
    );
    for (name, bytes, _) in &sizes {
        assert_eq!(*bytes, walked(&fs, &format!(r"C:\w\{name}")), "{name}");
    }
    // Any letter case finds the folder; folders the index has no contents for don't resolve.
    assert_eq!(from_index(&index, &fs, r"c:\W\APP", none).len(), 4);
    let cancel = AtomicBool::new(false);
    assert!(
        index
            .child_dir_sizes(Path::new(r"C:\w\app\node_modules"), none, &cancel)
            .is_none()
    );
    assert!(
        index
            .child_dir_sizes(Path::new(r"C:\w\jdocs"), none, &cancel)
            .is_none()
    );
    assert!(
        index
            .child_dir_sizes(Path::new(r"C:\other"), none, &cancel)
            .is_none()
    );
    cancel.store(true, Ordering::Relaxed);
    assert!(
        index
            .child_dir_sizes(Path::new(r"C:\w"), none, &cancel)
            .is_none()
    );
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folder_sizes_follow_the_delta() {
    let fs = size_tree();
    let index = Index::build(
        fs.as_ref(),
        &[PathBuf::from(r"C:\w")],
        2,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        true,
    );
    let file = |size| {
        Some(Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size,
            modified: 0,
        })
    };
    // Modified, deleted, a deleted folder, new files in an old and in a new folder, and a
    // change inside a folder that is walked anyway (not recorded: it can't count twice).
    let changes: Changes = vec![
        (PathBuf::from(r"C:\w\app\src\main.rs"), file(150)),
        (PathBuf::from(r"C:\w\app\src\lib.rs"), None),
        (PathBuf::from(r"C:\w\docs\old"), None),
        (PathBuf::from(r"C:\w\docs\new.pdf"), file(1)),
        (PathBuf::from(r"C:\w\fresh\a.txt"), file(2)),
        (PathBuf::from(r"C:\w\app\sys\s2.bin"), file(1000)),
        (PathBuf::from(r"C:\w\top2.txt"), file(1000)),
    ];
    let (index, delta) = with_changes(index, &changes);
    assert_eq!(
        from_index(&index, &fs, r"C:\w", Some(&delta)),
        [
            ("$Recycle.Bin".to_string(), 9, 1),
            ("app".to_string(), 4317 + 50 - 200, 5),
            ("docs".to_string(), 51, 2),
            ("fresh".to_string(), 2, 1),
        ]
    );
    // A removed folder (or one under it) has no size.
    assert!(
        index
            .child_dir_sizes(
                Path::new(r"C:\w\docs\old"),
                Some(&delta),
                &AtomicBool::new(false)
            )
            .is_none()
    );
}
