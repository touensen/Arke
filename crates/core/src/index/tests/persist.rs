// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of the saved index file.

use super::*;
use crate::index::persist::{Layout, MAGIC, validate_big, worth_reading_ahead};

/// Mapping the saved file: same results as reading it into memory, no heap use; a corrupt file
/// fails to open.
#[test]
fn opens_the_saved_file_without_copying_it() {
    let tmp_dir = tempfile::tempdir().unwrap();
    let dir = tmp_dir.path().to_path_buf();
    let path = dir.join("index.bin");
    let cursor = Cursor {
        journal: 7,
        usn: -3,
    };
    let index = sample().with_cursors(vec![Some(cursor)]);
    let mut file = std::fs::File::create(&path).unwrap();
    index.write_to(&mut file).unwrap();
    drop(file);
    {
        let mapped = Index::open(&path).unwrap();
        assert_eq!(mapped.len(), index.len());
        assert_eq!(mapped.cursor(0), Some(cursor));
        assert_eq!(mapped.heap_bytes(), 0, "not copied into memory");
        for query in ["report", "季報告", "ext:pdf", r"me\documents\"] {
            assert_eq!(
                paths(&find(&mapped, query, 10, false)),
                paths(&find(&index, query, 10, false)),
                "{query}"
            );
        }
    }
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - 5);
    std::fs::write(&path, &bytes).unwrap();
    assert!(Index::open(&path).is_err(), "truncated");
}

/// The file format version changed (8: cloud placeholders marked): a file of the previous one
/// is refused, so the service rebuilds it.
#[test]
fn files_of_the_previous_format_are_refused() {
    let mut bytes = Vec::new();
    sample().write_to(&mut bytes).unwrap();
    assert_eq!(&bytes[..8], MAGIC);
    bytes[..8].copy_from_slice(b"ARKEIDX7");
    let err = Index::read_from(&mut bytes.as_slice()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    let dir = std::env::temp_dir().join(format!("arke-index-v7-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        Index::read_header(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        Index::open(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Format 9 adds an extension area, whose tags a reader passes over when it doesn't know them, and
/// a file of format 8 (0.14) is still read, so an upgrade rebuilds nothing.
#[test]
fn format_8_is_still_read_and_extensions_come_back() {
    use crate::index::persist::tags;
    let mut index = sample();
    index.set_extension(tags::RULES, b"rules".to_vec());
    index.set_extension(77, vec![1, 2, 3]);
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    let back = Index::read_from(&mut bytes.as_slice()).unwrap();
    assert_eq!(back.len(), index.len());
    assert_eq!(back.extension(tags::RULES), Some(&b"rules"[..]));
    assert_eq!(back.extension(77), Some(&[1u8, 2, 3][..]));
    // Format 8 is the same columns with its magic and no extension area.
    let mut old = Vec::new();
    sample().write_to(&mut old).unwrap();
    old.truncate(old.len() - 8);
    old[..8].copy_from_slice(b"ARKEIDX8");
    let read = Index::read_from(&mut old.as_slice()).unwrap();
    assert_eq!(read.len(), index.len());
    assert!(read.extension(tags::RULES).is_none());
    for query in ["report", "ext:pdf"] {
        assert_eq!(
            paths(&find(&read, query, 10, false)),
            paths(&find(&index, query, 10, false)),
            "{query}"
        );
    }
}

/// Black-tech #6: choosing between the two saved files reads only their headers; the columns
/// are validated when the chosen one is opened.
#[test]
fn the_header_is_read_without_the_columns() {
    let dir = std::env::temp_dir().join(format!("arke-index-header-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    let index = sample();
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let header = Index::read_header(&path).unwrap();
    assert_eq!(
        header,
        IndexHeader {
            roots: index.roots().to_vec(),
            built_at: index.built_at(),
            skipped_build_dirs: false,
            excluded_hash: 0,
            rules: None,
        }
    );
    // A damaged name pool: the header still reads, opening refuses the file.
    let names = Layout::parse(&bytes).unwrap().names;
    bytes[names] = 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(Index::read_header(&path).unwrap(), header);
    assert!(Index::open(&path).is_err());
    // Cut short: the columns it announces don't fit, refused from the header alone.
    bytes.truncate(bytes.len() - 5);
    std::fs::write(&path, &bytes).unwrap();
    assert!(Index::read_header(&path).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reading ahead only with memory to spare, and the mapping stays usable after it.
#[test]
fn reads_ahead_only_with_memory_to_spare() {
    assert!(worth_reading_ahead(100, 400));
    assert!(!worth_reading_ahead(101, 400));
    assert!(!worth_reading_ahead(1, 0));

    let dir = std::env::temp_dir().join(format!("arke-index-ahead-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    let index = sample();
    let mut file = std::fs::File::create(&path).unwrap();
    index.write_to(&mut file).unwrap();
    drop(file);
    let mut ahead = None;
    let mapped = Index::open_with(&path, |r| ahead = Some(r)).unwrap();
    let ahead = ahead.unwrap();
    // Done or skipped depending on this machine's free memory; either way harmless.
    let _ = ahead.run();
    drop(ahead);
    for query in ["report", "季報告", "ext:pdf"] {
        assert_eq!(
            find(&mapped, query, 10, false),
            find(&index, query, 10, false),
            "{query}"
        );
    }
    drop(mapped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sizes take 4 bytes; 4 GiB - 1 and more go to a table of their own and come back exact,
/// in memory, read back and mapped, for searches and size filters alike.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn big_sizes_round_trip() {
    const GIB4: u64 = 1 << 32;
    let edge = [0, 1, GIB4 - 2, GIB4 - 1, GIB4, GIB4 + 1, 5 << 40, u64::MAX];
    let mut index = Index {
        roots: vec![PathBuf::from(r"C:\")],
        ..Index::default()
    };
    let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
    // Mixed: a small one after every one of them.
    let mut want = vec![0u64];
    for (i, &size) in edge.iter().enumerate() {
        index
            .push(root, &format!("big{i}.bin"), 0, size, 0)
            .unwrap();
        index
            .push(root, &format!("small{i}.txt"), 0, i as u64, 0)
            .unwrap();
        want.extend([size, i as u64]);
    }
    let sizes = |index: &Index| (0..index.len()).map(|i| index.size(i)).collect::<Vec<_>>();
    assert_eq!(sizes(&index), want);
    assert_eq!(index.big_ids.len(), 5, "from 4 GiB - 1 up");

    let dir = std::env::temp_dir().join(format!("arke-index-big-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.bin");
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let copied = Index::read_from(&mut bytes.as_slice()).unwrap();
    let mapped = Index::open(&path).unwrap();
    assert_eq!(sizes(&copied), want);
    assert_eq!(sizes(&mapped), want);

    let by_size = |index: &Index, query: &str| {
        let mut found: Vec<(String, u64)> = find(index, query, 50, false)
            .iter()
            .map(|h| (h.path.display().to_string(), h.size))
            .collect();
        found.sort();
        found
    };
    let named = |i: usize| (format!(r"C:\big{i}.bin"), edge[i]);
    for query in ["big", "size:>=4gb", "big size:4294967295", "size:4gb..5tb"] {
        let expected = match query {
            "big" => (0..edge.len()).map(named).collect::<Vec<_>>(),
            "size:>=4gb" => vec![named(4), named(5), named(6), named(7)],
            "big size:4294967295" => vec![named(3)],
            _ => vec![named(4), named(5), named(6)],
        };
        assert_eq!(by_size(&index, query), expected, "{query}");
        assert_eq!(by_size(&copied, query), expected, "{query} read back");
        assert_eq!(by_size(&mapped, query), expected, "{query} mapped");
    }

    // A failed listing takes its big sizes back out with its items.
    let mut index = flat(2);
    let (before, pool_len) = (index.len(), index.name_bytes());
    index.push(0, "huge.iso", 0, 6 << 40, 0).unwrap();
    index.truncate(before, pool_len);
    assert_eq!((index.len(), index.big_ids.len()), (before, 0));
    index.push(0, "next.txt", 0, 3, 0).unwrap();
    assert_eq!(index.size(before), 3);

    // Big sizes out of order or past the items: refused.
    assert!(validate_big(&[1, 1], 5).is_err());
    assert!(validate_big(&[5], 5).is_err());
    assert!(validate_big(&[0, 4], 5).is_ok());
    drop(mapped);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn round_trips_through_bytes_and_rejects_garbage() {
    let cursor = Cursor {
        journal: 0xABCD_0123_4567_89EF,
        usn: 1_234_567_890_123,
    };
    let index = sample().with_cursors(vec![Some(cursor)]);
    let mut bytes = Vec::new();
    index.write_to(&mut bytes).unwrap();
    let back = Index::read_from(&mut bytes.as_slice()).unwrap();
    assert_eq!(back.len(), index.len());
    assert_eq!(back.roots(), index.roots());
    assert_eq!(back.cursor(0), Some(cursor), "journal position is saved");
    assert_eq!(back.cursor(1), None);
    assert_eq!(
        paths(&find(&back, "report", 10, false)),
        paths(&find(&index, "report", 10, false))
    );
    assert!(Index::read_from(&mut &b"garbage!"[..]).is_err());
    bytes.truncate(bytes.len() - 3);
    assert!(Index::read_from(&mut bytes.as_slice()).is_err());
}
