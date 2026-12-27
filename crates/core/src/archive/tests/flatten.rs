// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Extract to name\": an archive that is one folder doesn't get a second folder around it (#450).

use super::*;

/// Extracts a zip made of `entries` into `<sandbox>\out` and flattens it like the app does.
fn extract_flat(sb: &Sandbox, entries: &[(&[u8], &[u8])]) -> PathBuf {
    let zip_path = sb.0.join("pack.zip");
    write_zip(&zip_path, entries);
    let out = sb.0.join("pack");
    let cancel = AtomicBool::new(false);
    extract(&zip_path, &out, ArchiveKind::Zip, &opts(&cancel, &|_| {})).unwrap();
    flatten_single_folder(&out).unwrap();
    out
}

#[test]
fn single_top_level_folder_is_not_wrapped_again() {
    let sb = Sandbox::new("flatten-one");
    let out = extract_flat(
        &sb,
        &[
            (b"pack/", b""),
            (b"pack/a.txt", b"one"),
            (b"pack/sub/", b""),
            (b"pack/sub/b.txt", b"two"),
        ],
    );
    assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "one");
    assert_eq!(fs::read_to_string(out.join("sub/b.txt")).unwrap(), "two");
    assert!(!out.join("pack").exists(), "no pack\\pack");
}

#[test]
fn single_top_level_folder_with_another_name_is_flattened_too() {
    let sb = Sandbox::new("flatten-other");
    let out = extract_flat(&sb, &[(b"project-1.2/readme.txt", b"hi")]);
    assert_eq!(fs::read_to_string(out.join("readme.txt")).unwrap(), "hi");
    assert!(!out.join("project-1.2").exists());
}

#[test]
fn a_child_named_like_the_folder_survives() {
    let sb = Sandbox::new("flatten-clash");
    let out = extract_flat(
        &sb,
        &[(b"pack/pack/deep.txt", b"deep"), (b"pack/top.txt", b"top")],
    );
    assert_eq!(fs::read_to_string(out.join("top.txt")).unwrap(), "top");
    assert_eq!(
        fs::read_to_string(out.join("pack/deep.txt")).unwrap(),
        "deep"
    );
    assert!(!out.join("pack.arke-flatten").exists());
}

#[test]
fn several_top_level_items_keep_the_folder() {
    let sb = Sandbox::new("flatten-several");
    let out = extract_flat(&sb, &[(b"one/a.txt", b"1"), (b"two/b.txt", b"2")]);
    assert_eq!(fs::read_to_string(out.join("one/a.txt")).unwrap(), "1");
    assert_eq!(fs::read_to_string(out.join("two/b.txt")).unwrap(), "2");
    let sb2 = Sandbox::new("flatten-loose");
    let loose = extract_flat(&sb2, &[(b"dir/a.txt", b"1"), (b"readme.txt", b"2")]);
    assert!(loose.join("dir/a.txt").is_file());
    assert!(loose.join("readme.txt").is_file());
}

#[test]
fn a_single_file_is_left_alone() {
    let sb = Sandbox::new("flatten-file");
    let out = extract_flat(&sb, &[(b"only.txt", b"x")]);
    assert_eq!(fs::read_to_string(out.join("only.txt")).unwrap(), "x");
}
