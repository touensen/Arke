// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Entry names with control characters are drawn on one line (#1955); the listing keeps them.

use super::*;

#[test]
fn control_characters_show_as_spaces() {
    assert_eq!(one_line("a\nb\r\nc\td\u{7f}e"), "a b  c d e");
    assert_eq!(one_line("dir/中文.txt"), "dir/中文.txt");
}

#[test]
fn a_name_without_control_characters_is_not_copied() {
    assert!(matches!(
        one_line("plain name.txt"),
        std::borrow::Cow::Borrowed(_)
    ));
}

#[test]
fn a_listed_name_with_a_line_feed_keeps_it_and_shows_on_one_line() {
    let sb = Sandbox::new("one-line");
    let path = sb.0.join("lf.zip");
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    zip.start_file("folder/first\nsecond.txt", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"x").unwrap();
    zip.finish().unwrap();
    let listing = list_path(ArchiveKind::Zip, &path, 10, &fake_big5).unwrap();
    assert_eq!(listing.items.len(), 1);
    let item = &listing.items[0];
    assert_eq!(item.path, "folder/first\nsecond.txt");
    assert_eq!(one_line(&item.path), "folder/first second.txt");
}
