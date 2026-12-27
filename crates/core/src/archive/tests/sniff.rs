// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! An archive is read as what its first bytes say it is; its name only decides when they say
//! nothing. A compressed tar called `x.tar`, a plain tar called `x.tar.gz`, a zip called `x.tar`:
//! listing it as a folder, listing it for the preview and extracting it all work.

use super::tree::{paths, try_tree};
use super::*;

const BODY: &[u8] = b"what the archive holds";

fn tar_bytes() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(BODY.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, "a.txt", BODY).unwrap();
    builder.into_inner().unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

fn zip_bytes(scratch: &Path) -> Vec<u8> {
    write_zip(scratch, &[(b"a.txt", BODY)]);
    fs::read(scratch).unwrap()
}

fn seven_bytes(scratch: &Path) -> Vec<u8> {
    let mut writer = sevenz_rust2::ArchiveWriter::create(scratch).unwrap();
    writer
        .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(BODY))
        .unwrap();
    writer.finish().unwrap();
    fs::read(scratch).unwrap()
}

#[test]
fn the_first_bytes_name_the_format() {
    let mut ustar = vec![0_u8; HEAD_LEN];
    ustar[257..262].copy_from_slice(b"ustar");
    let cases: [(&[u8], Option<ArchiveKind>); 11] = [
        (&[0x1f, 0x8b, 0x08, 0x00], Some(ArchiveKind::TarGz)),
        (&[0xfd, b'7', b'z', b'X', b'Z', 0], Some(ArchiveKind::TarXz)),
        (b"BZh9", Some(ArchiveKind::TarBz2)),
        (&[0x28, 0xb5, 0x2f, 0xfd, 0], Some(ArchiveKind::TarZst)),
        (b"PK\x03\x04", Some(ArchiveKind::Zip)),
        (b"PK\x05\x06", Some(ArchiveKind::Zip)),
        (
            &[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, 0],
            Some(ArchiveKind::SevenZip),
        ),
        (b"Rar!\x1a\x07\x00", Some(ArchiveKind::Rar)),
        (b"Rar!\x1a\x07\x01\x00", Some(ArchiveKind::Rar)),
        (&ustar, Some(ArchiveKind::Tar)),
        // Text, and a file too short to say anything, leave it to the name.
        (b"BZh", None),
    ];
    for (head, kind) in cases {
        assert_eq!(kind_by_head(head), kind, "{head:?}");
    }
    assert_eq!(kind_by_head(b"just some text"), None);
    assert_eq!(kind_by_head(&[]), None);
}

#[test]
fn a_file_the_bytes_say_nothing_of_keeps_its_names_format() {
    let sb = Sandbox::new("sniff-name");
    let path = sb.0.join("old.tar");
    // A tar of the oldest kind has no `ustar` mark: it is only known by its name.
    let mut builder = tar::Builder::new(File::create(&path).unwrap());
    let mut header = tar::Header::new_old();
    header.set_size(BODY.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, "a.txt", BODY).unwrap();
    builder.into_inner().unwrap();
    let listing = list_path(ArchiveKind::Tar, &path, 10, &fake_big5).unwrap();
    assert_eq!(listing.items.len(), 1);
}

#[test]
fn an_archive_is_read_as_what_its_bytes_say() {
    let sb = Sandbox::new("sniff");
    let tar = tar_bytes();
    let cases = [
        ("gzip-in-tar-name.tar", gzip(&tar)),
        ("tar-in-tgz-name.tar.gz", tar.clone()),
        ("tar-in-zip-name.zip", tar),
        ("zip-in-tar-name.tar", zip_bytes(&sb.0.join("made.zip"))),
        ("gzip-in-zip-name.zip", gzip(&tar_bytes())),
        ("seven-in-zip-name.zip", seven_bytes(&sb.0.join("made.7z"))),
        ("zip-in-7z-name.7z", zip_bytes(&sb.0.join("made.zip"))),
    ];
    for (name, bytes) in cases {
        let dir = sb.0.join(name.replace('.', "_"));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        let kind = archive_kind(name).unwrap();

        let listing = list_path(kind, &path, 100, &fake_big5)
            .unwrap_or_else(|e| panic!("{name}: list_path: {e:?}"));
        let listed: Vec<&str> = listing.items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(listed, ["a.txt"], "{name}: list_path");

        let tree = try_tree(&path, None).unwrap_or_else(|e| panic!("{name}: read_tree: {e:?}"));
        assert_eq!(paths(&tree), ["a.txt"], "{name}: read_tree");

        let out = dir.join("out");
        let cancel = AtomicBool::new(false);
        let summary = extract(&path, &out, kind, &opts(&cancel, &|_| {}))
            .unwrap_or_else(|e| panic!("{name}: extract: {e:?}"));
        assert_eq!(summary.files, 1, "{name}: extract");
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), BODY, "{name}");
    }
}
