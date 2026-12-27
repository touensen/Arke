// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Benchmarks, run by hand (`--ignored`).

use std::collections::HashSet;
use std::io::Write;
use std::sync::atomic::Ordering;

use super::*;
use crate::index::search::{FORCE_FIRST_PASS, Needle};

/// Folder sizes from the index vs walking (`cargo test --release -p arke-core -- --ignored
/// --nocapture folder_size_speed`). Builds a tree under `%TEMP%` and removes it afterwards.
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn folder_size_speed() {
    let tmp_dir = tempfile::tempdir().unwrap();
    let root = tmp_dir.path().to_path_buf();
    for top in 0..20 {
        for sub in 0..50 {
            let dir = root
                .join(format!("top{top:02}"))
                .join(format!("sub{sub:02}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..100 {
                std::fs::write(dir.join(format!("f{f:03}.txt")), [0u8; 10]).unwrap();
            }
        }
    }
    let fs = crate::fs::RealFs;
    let cancel = AtomicBool::new(false);
    let t = std::time::Instant::now();
    let mut walked = 0;
    for top in 0..20 {
        walked += crate::dirsize::dir_size(&fs, &root.join(format!("top{top:02}")), &cancel)
            .unwrap()
            .bytes;
    }
    let walk_time = t.elapsed();
    let t = std::time::Instant::now();
    let index = Index::build(
        &fs,
        std::slice::from_ref(&root),
        8,
        &cancel,
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let build_time = t.elapsed();
    let t = std::time::Instant::now();
    let sizes = index.child_dir_sizes(&root, None, &cancel).unwrap();
    let index_time = t.elapsed();
    let from_index: u64 = sizes.iter().map(|c| c.size.bytes).sum();
    assert_eq!(from_index, walked);
    println!(
        "{} files in 20 folders: walk {walk_time:?}, index pass {index_time:?} \
         (one-off build {build_time:?})",
        index.len()
    );
    // The pass over a large index, for a folder near the root.
    let mut big = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let top = big.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let mut dirs = vec![top];
    for i in 0..20_000u32 {
        let parent = dirs[(i as usize) / 20];
        dirs.push(big.push(parent, &format!("d{i}"), FLAG_DIR, 0, 0).unwrap());
    }
    for i in 0..3_000_000u32 {
        big.push(dirs[i as usize % dirs.len()], &format!("f{i}"), 0, 10, 0);
    }
    let t = std::time::Instant::now();
    let sizes = big
        .child_dir_sizes(Path::new(r"C:\"), None, &cancel)
        .unwrap();
    println!(
        "{} items: {} subfolders of C:\\ in {:?}",
        big.len(),
        sizes.len(),
        t.elapsed()
    );
    // What the Properties window asks for a whole drive: categories and space on disk too.
    let t = std::time::Instant::now();
    let (_, usage) = big
        .usage_below(Path::new(r"C:\"), None, 4096, &cancel)
        .unwrap();
    println!(
        "{} items: Properties usage of C:\\ ({} folders inside) in {:?}",
        big.len(),
        usage.len(),
        t.elapsed()
    );
}

/// Builds an index from `text`, one full path per line (a trailing `\` marks a folder; a path
/// that has children is a folder anyway). Sizes are made up from the name length. Returns the
/// index and its distinct names.
fn index_from_paths(text: &str) -> (Index, HashSet<&str>) {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut index = Index::default();
    index.reserve(lines.len(), text.len() / 4);
    // Every path added so far (slices of `text`) -> its id.
    let mut ids: HashMap<&str, u32> = HashMap::with_capacity(lines.len());
    let mut unique: HashSet<&str> = HashSet::new();
    for line in lines {
        let folder_line = line.ends_with('\\');
        let path = line.trim_end_matches('\\');
        let Some(cut) = path.find('\\') else {
            continue;
        };
        let root = &line[..=cut];
        let mut parent = if let Some(&id) = ids.get(root) {
            id
        } else {
            let Some(id) = index.push(NO_PARENT, root, FLAG_DIR, 0, 0) else {
                break;
            };
            index.roots.push(PathBuf::from(root));
            ids.insert(root, id);
            unique.insert(root);
            id
        };
        let parts: Vec<&str> = path[cut + 1..].split('\\').collect();
        let last = parts.len().saturating_sub(1);
        let mut start = cut + 1;
        for (k, part) in parts.into_iter().enumerate() {
            let end = start + part.len();
            let key = &path[..end];
            start = end + 1;
            if part.is_empty() {
                continue;
            }
            let folder = k < last || folder_line;
            if let Some(&id) = ids.get(key) {
                if folder {
                    index.nodes.owned()[id as usize].add_flags(FLAG_DIR);
                }
                parent = id;
                continue;
            }
            let (flags, size) = if folder {
                (FLAG_DIR, 0)
            } else {
                (0, part.len() as u64 * 1000)
            };
            let Some(id) = index.push(parent, part, flags, size, 0) else {
                break;
            };
            ids.insert(key, id);
            unique.insert(part);
            parent = id;
        }
    }
    index.dedup = None;
    index.shrink_to_fit();
    (index, unique)
}

/// Whole-index numbers from a real disk's paths, the same code on every branch, so runs can
/// be compared: set `ARKE_INDEX_BENCH_NAMES` to a UTF-8 file with one full path per line
/// (`index_from_paths`) and run `cargo test --release -p arke-core -- --ignored --nocapture
/// index_bench_from_paths`. Prints the sizes, build and load times, and per query the median
/// of 20 runs with a checksum of the hits (equal checksums: equal results).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its numbers"
)]
fn index_bench_from_paths() {
    use std::fmt::Write as _;
    let Ok(list) = std::env::var("ARKE_INDEX_BENCH_NAMES") else {
        println!("set ARKE_INDEX_BENCH_NAMES to a file with one full path per line");
        return;
    };
    let text = std::fs::read_to_string(&list).unwrap();
    let mb = |bytes: usize| bytes as f64 / 1e6;

    let t = std::time::Instant::now();
    let (built, unique) = index_from_paths(&text);
    let build_time = t.elapsed();
    println!(
        "items {}, unique names {}, build {build_time:.2?} (includes parsing the list)",
        built.len(),
        unique.len()
    );
    println!(
        "memory: heap {:.1} MB (all columns), name storage {:.1} MB, nodes {:.1} MB",
        mb(built.heap_bytes()),
        mb(built.name_bytes()),
        mb(built.len() * size_of::<Node>())
    );

    let dir = std::env::temp_dir().join(format!("arke-index-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    {
        let mut w = io::BufWriter::new(std::fs::File::create(&path).unwrap());
        built.write_to(&mut w).unwrap();
        w.flush().unwrap();
    }
    let file_size = std::fs::metadata(&path).unwrap().len();
    drop(built);
    let t = std::time::Instant::now();
    let index = Index::open(&path).unwrap();
    let load_time = t.elapsed();
    println!(
        "saved file {:.1} MB, load (map and validate, file cached) {load_time:.2?}",
        file_size as f64 / 1e6
    );

    // Longest name, ties broken by the text: the same "rare long name" on every branch.
    let longest = unique
        .iter()
        .copied()
        .max_by_key(|n| (n.len(), *n))
        .unwrap_or("x")
        .to_owned();
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    for text in ["a", "png", longest.as_str(), "報告", r"windows\dll"] {
        let query = q(text);
        let hits = index.find(&query, 100, false, threads);
        let mut listed = String::new();
        for h in &hits {
            let _ = writeln!(listed, "{}|{}", h.score, h.path.display());
        }
        let mut times: Vec<Duration> = (0..20)
            .map(|_| {
                let t = std::time::Instant::now();
                std::hint::black_box(index.find(&query, 100, false, threads));
                t.elapsed()
            })
            .collect();
        times.sort_unstable();
        println!(
            "{:>24}: {:>3} hits, checksum {:016x}, median {:>9.2?} ({threads} threads)",
            text.chars().take(24).collect::<String>(),
            hits.len(),
            name_hash(&listed),
            times[times.len() / 2]
        );
    }
    drop(index);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the first pass over the distinct names stops paying, from a real disk's paths (the
/// list `index_bench_from_paths` takes, `ARKE_INDEX_BENCH_NAMES`): `cargo test --release -p
/// arke-core -- --ignored --nocapture first_pass_crossover`. Per query of short terms: the
/// share of names the char mask lets through, the median of 20 runs with the first pass and
/// item by item, and which one `first_pass_pays` picks. [`BROAD_SHARE`] should sit where the
/// faster one changes.
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its numbers"
)]
fn first_pass_crossover() {
    let Ok(list) = std::env::var("ARKE_INDEX_BENCH_NAMES") else {
        println!("set ARKE_INDEX_BENCH_NAMES to a file with one full path per line");
        return;
    };
    let paths = std::fs::read_to_string(&list).unwrap();
    let (index, unique) = index_from_paths(&paths);
    println!("items {}, unique names {}", index.len(), unique.len());
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let letters: Vec<String> = ('a'..='z').map(String::from).collect();
    let more = [
        "ab",
        "er",
        "in",
        "st",
        "zq",
        "e s",
        "a ext:txt",
        "1",
        "_",
        ".",
    ];
    for text in letters.iter().map(String::as_str).chain(more) {
        let query = q(text);
        let (_, name) = split_query(query.text.trim());
        let (passed, sampled) = index.mask_share(Needle::new(name));
        let median = |on: Option<bool>| {
            let mut times: Vec<Duration> = (0..20)
                .map(|_| {
                    FORCE_FIRST_PASS.set(on);
                    let t = std::time::Instant::now();
                    std::hint::black_box(index.find(&query, 100, false, threads));
                    let took = t.elapsed();
                    FORCE_FIRST_PASS.set(None);
                    took
                })
                .collect();
            times.sort_unstable();
            times[times.len() / 2]
        };
        let (two_pass, per_item, auto) = (median(Some(true)), median(Some(false)), median(None));
        let picks = index.first_pass_pays(name, Some(Needle::new(name)));
        println!(
            "{text:>10}: mask share {:>5.1}%, first pass {two_pass:>9.2?}, item by item \
             {per_item:>9.2?}, picked {} ({auto:>9.2?})",
            100.0 * passed as f64 / sampled.max(1) as f64,
            if picks { "first pass" } else { "item by item" }
        );
    }
}

/// Query speed over many items (`cargo test -p arke-core -- --ignored --nocapture
/// index_speed`).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn index_speed() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    // A CJK word keeps the non-ASCII match path in the measurement.
    let words = [
        "report",
        "photo",
        "季報告",
        "main",
        "readme",
        "cargo",
        "index",
        "src",
    ];
    for i in 0..2_000_000u32 {
        let name = format!(
            "{}_{i:07}.{}",
            words[i as usize % words.len()],
            ["txt", "rs", "jpg"][i as usize % 3]
        );
        index.push(root + i / 1000, &name, 0, u64::from(i), 1_700_000_000 + i);
    }
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    // Median of many runs: one keystroke is one query, so this is the per-keystroke latency.
    let median = |text: &str| {
        let query = q(text);
        let mut times: Vec<Duration> = (0..41)
            .map(|_| {
                let t = std::time::Instant::now();
                std::hint::black_box(index.find(&query, 50, false, threads));
                t.elapsed()
            })
            .collect();
        times.sort_unstable();
        times[times.len() / 2]
    };
    for text in [
        "r",
        "rp",
        "rprt",
        "季報",
        "main_00012",
        "zzzz",
        "ext:rs size:>1000000",
    ] {
        let hits = index.find(&q(text), 50, false, threads).len();
        println!(
            "{text:>22}: {hits:>2} hits, median {:>9.2?} ({threads} threads, {} items)",
            median(text),
            index.len()
        );
    }
    // A small index, where getting the scan going weighs the most.
    let small = Index {
        nodes: Column::Owned(index.nodes[..40_000].to_vec()),
        // index_speed's sizes are all small.
        sizes: Column::Owned(index.sizes[..40_000].to_vec()),
        mtimes: Column::Owned(index.mtimes[..40_000].to_vec()),
        attrs: Column::Owned(index.attrs[..40_000].to_vec()),
        names: Names::Owned(index.names.to_string()),
        name_marks: Column::Owned(index.name_marks.to_vec()),
        name_count: index.name_count,
        roots: index.roots.clone(),
        ..Index::default()
    };
    let zzzz = q("zzzz");
    let mut times: Vec<Duration> = (0..201)
        .map(|_| {
            let t = std::time::Instant::now();
            std::hint::black_box(small.find(&zzzz, 50, false, threads));
            t.elapsed()
        })
        .collect();
    times.sort_unstable();
    println!(
        "{:>22}: median {:>9.2?} ({} items)",
        "zzzz (small)",
        times[times.len() / 2],
        small.len()
    );
}

/// Comparing the folders of one batch of changes with a 4M-item index: one pass for all of them
/// (`cargo test --release -p arke-core -- --ignored --nocapture children_of_speed`).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn children_of_speed() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let mut dirs = Vec::new();
    for d in 0..4000u32 {
        dirs.push(
            index
                .push(root, &format!("dir{d:04}"), FLAG_DIR, 0, 0)
                .unwrap(),
        );
    }
    for i in 0..4_000_000u32 {
        index.push(
            dirs[(i % 4000) as usize],
            &format!("file_{i:07}.txt"),
            0,
            1,
            0,
        );
    }
    for count in [1usize, 100, 2000] {
        let wanted: Vec<PathBuf> = (0..count)
            .map(|d| PathBuf::from(format!(r"C:\dir{:04}", d * 2 % 4000)))
            .collect();
        let t = std::time::Instant::now();
        let got = index.children_of(&wanted, &AtomicBool::new(false));
        println!(
            "children_of {count} folders in {} items: {:?} ({} children)",
            index.len(),
            t.elapsed(),
            got.iter().map(|(_, c)| c.len()).sum::<usize>()
        );
    }
}

/// Folding 100k changes into a 4M-item index, what replaces a full rebuild when the delta
/// fills up (`cargo test --release -p arke-core -- --ignored --nocapture merge_speed`).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn merge_speed() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    let mut dirs = Vec::new();
    for d in 0..4000u32 {
        dirs.push(
            index
                .push(root, &format!("dir{d:04}"), FLAG_DIR, 0, 0)
                .unwrap(),
        );
    }
    for i in 0..4_000_000u32 {
        index.push(
            dirs[(i % 4000) as usize],
            &format!("file_{i:07}.txt"),
            0,
            1,
            0,
        );
    }
    let seen = Seen {
        is_dir: false,
        hidden: false,
        cloud: false,
        attrs: 0,
        size: 7,
        modified: 0,
    };
    let mut changes: Changes = Vec::with_capacity(100_000);
    for i in 0..100_000u32 {
        let path = PathBuf::from(format!(r"C:\dir{:04}\file_{i:07}.txt", i % 4000));
        // Half changed in place, a quarter deleted, a quarter new.
        let seen = match i % 4 {
            0 | 1 => Some(seen),
            2 => None,
            _ => {
                changes.push((
                    PathBuf::from(format!(r"C:\dir{:04}\new_{i:07}.txt", i % 4000)),
                    Some(seen),
                ));
                continue;
            }
        };
        changes.push((path, seen));
    }
    let t = std::time::Instant::now();
    let (index, delta) = with_changes(index, &changes);
    println!("recorded {} changes: {:?}", changes.len(), t.elapsed());
    let t = std::time::Instant::now();
    let merged = index
        .merged(
            Some(&delta),
            None,
            &BuildRules::default(),
            &AtomicBool::new(false),
        )
        .unwrap();
    println!(
        "merged {} changes into {} items: {:?} ({} items after, {} unplaced)",
        changes.len(),
        index.len(),
        t.elapsed(),
        merged.index.len(),
        merged.unplaced.len()
    );
}

/// Fast typing: four queries 2 ms apart, each on its own thread like the app's. Latency of
/// the last one, with the earlier ones left running or cancelled (`cargo test --release -p
/// arke-core -- --ignored --nocapture typing_burst_speed`).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn typing_burst_speed() {
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    for i in 0..2_000_000u32 {
        let name = format!("{}_{i:07}.txt", ["report", "photo", "main"][i as usize % 3]);
        index.push(root + i / 1000, &name, 0, u64::from(i), 0);
    }
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let texts = ["r", "rp", "rpr", "rprt"].map(q);
    for cancel in [false, true] {
        let mut last: Vec<Duration> = (0..21)
            .map(|_| {
                let flags: Vec<AtomicBool> = texts.iter().map(|_| AtomicBool::new(false)).collect();
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for (k, query) in texts.iter().enumerate() {
                        if cancel && k > 0 {
                            flags[k - 1].store(true, Ordering::Relaxed);
                        }
                        let flag = &flags[k];
                        let index = &index;
                        let started = std::time::Instant::now();
                        handles.push(scope.spawn(move || {
                            index.search(&Search {
                                query,
                                limit: 50,
                                show_hidden: false,
                                threads,
                                within: None,
                                collect_matched: false,
                                cancel: Some(flag),
                            });
                            started.elapsed()
                        }));
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    handles.pop().unwrap().join().unwrap()
                })
            })
            .collect();
        last.sort_unstable();
        println!(
            "typing burst, earlier queries {}: last query median {:>9.2?}",
            if cancel { "cancelled" } else { "left running" },
            last[last.len() / 2]
        );
    }
}

/// Cost of the final ranking (`crate::rank`) on top of a query over 1M items, with a full
/// visit history (`cargo test --release -p arke-core -- --ignored --nocapture rank_speed`).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn rank_speed() {
    use crate::frecency::Frecency;
    use crate::rank::{RankSignals, Stat, frecent_hits, merge};
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    // 1000 folders of 1000 files; many identical names, like README.md on a developer disk.
    let words = [
        "report",
        "photo",
        "readme",
        "main",
        "index",
        "季報告",
        "cargo",
        "notes",
    ];
    let mut dirs = Vec::new();
    for d in 0..1000u32 {
        dirs.push(
            index
                .push(root, &format!("dir{d:04}"), FLAG_DIR, 0, 0)
                .unwrap(),
        );
    }
    for i in 0..1_000_000u32 {
        let w = words[i as usize % words.len()];
        let name = if i % 7 == 0 {
            format!("{w}.md")
        } else {
            format!("{w}_{i:07}.txt")
        };
        index.push(
            dirs[(i / 1000) as usize],
            &name,
            0,
            u64::from(i),
            1_700_000_000 + i,
        );
    }
    let now = 1_800_000_000;
    let mut history = Frecency::default();
    for i in 0..crate::frecency::MAX_ITEMS as u32 {
        let w = words[i as usize % words.len()];
        history.record(
            Path::new(&format!(r"C:\dir{:04}\{w}.md", i % 1000)),
            false,
            now + u64::from(i) * 60,
        );
    }
    let snapshot = Arc::new(history.snapshot(now + 86_400));
    let signals = RankSignals::new(
        Some(Arc::clone(&snapshot)),
        Some(Path::new(r"C:\Users\me")),
        &[PathBuf::from(r"C:\Windows")],
    );
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let stat = |_: &Path| {
        Some(Stat {
            is_dir: false,
            size: 1,
            modified: None,
            hidden: false,
        })
    };
    for text in [
        "readme",
        "rprt",
        "季報",
        "main_00012",
        "notes ext:md",
        "zzzz",
    ] {
        let query = q(text);
        let mut search = Duration::MAX;
        let mut ranked = Duration::MAX;
        let mut out = Vec::new();
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let hits = index.find(&query, 1000, false, threads);
            search = search.min(t.elapsed());
            let t = std::time::Instant::now();
            let extra = frecent_hits(&snapshot, &query, false, 32, |_| true, stat);
            out = merge(hits, extra, &query, &signals, 1000);
            ranked = ranked.min(t.elapsed());
        }
        println!(
            "{text:>14}: {:>4} hits, search {search:>9.2?}, rank {ranked:>9.2?}  {}",
            out.len(),
            out.first().map_or_default(|h| h.path.display().to_string())
        );
    }
}

/// Real disk (lists directories only, opens no files): `cargo test --release -p arke-core --
/// --ignored --nocapture real_drive_index`
#[test]
#[ignore = "benchmark; run manually (walks the whole local drive)"]
#[expect(
    clippy::print_stdout,
    reason = "a benchmark run by hand prints its timings"
)]
fn real_drive_index() {
    let roots: Vec<PathBuf> = std::env::var("ARKE_INDEX_ROOTS")
        .unwrap_or_else(|_| r"C:\".into())
        .split(';')
        .map(PathBuf::from)
        .collect();
    let threads = 8;
    let t = std::time::Instant::now();
    let index = Index::build(
        &crate::fs::RealFs,
        &roots,
        threads,
        &AtomicBool::new(false),
        &BuildProgress::default(),
        &|| {},
        false,
    );
    println!(
        "build {roots:?}: {} items, {:.1} s, {:.0} MB (names {:.0} MB)",
        index.len(),
        t.elapsed().as_secs_f32(),
        index.heap_bytes() as f64 / 1e6,
        index.names.len() as f64 / 1e6
    );
    let mut bytes = Vec::new();
    let t = std::time::Instant::now();
    index.write_to(&mut bytes).unwrap();
    let back = Index::read_from(&mut bytes.as_slice()).unwrap();
    println!(
        "save+load: {:.0} MB, {:?} ({} items)",
        bytes.len() as f64 / 1e6,
        t.elapsed(),
        back.len()
    );
    let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    for text in [
        "cargo.toml",
        "rprt",
        "notepad",
        r"system32\drivers\etc",
        "zzzzqq",
        "ext:pdf size:>10mb",
        "dm:7d",
        "c",
        "ca",
        // Non-ASCII query path.
        "季報",
    ] {
        // Take the best of several runs (the first is affected by caching).
        let mut best = Duration::MAX;
        let mut hits = Vec::new();
        for _ in 0..5 {
            let t = std::time::Instant::now();
            hits = index.find(&q(text), 50, false, cpus);
            best = best.min(t.elapsed());
        }
        println!(
            "{text:>24}: {:>2} hits, {:>8.2?}  {}",
            hits.len(),
            best,
            hits.first()
                .map_or_default(|h| h.path.display().to_string())
        );
    }
    // Narrow while typing: c -> ca -> car -> carg -> cargo.
    let mut within: Option<Vec<u32>> = None;
    for text in ["c", "ca", "car", "carg", "cargo"] {
        let narrowable = text.len() >= 3;
        let t = std::time::Instant::now();
        let query = q(text);
        let result = index.search(&Search {
            query: &query,
            limit: 50,
            show_hidden: false,
            threads: cpus,
            within: within.as_deref(),
            collect_matched: narrowable,
            cancel: None,
        });
        println!(
            "{text:>24}: {:>8.2?}  narrowed to {}",
            t.elapsed(),
            result.matched.as_ref().map_or(0, Vec::len)
        );
        within = result.matched;
    }
}
