// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::collections::HashSet;

use super::*;
use crate::fake::FakeFs;
use crate::{Entry, EntryKind, Fs as _};

/// `/a/b` as a path on this system's disk: `C:\a\b` on Windows.
fn disk(path: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(format!("C:{}", path.replace('/', r"\")))
    } else {
        PathBuf::from(path)
    }
}

/// `/a/pack.zip!/b` as the canonical text of a place: `archive://C:/a/pack.zip!/b` on Windows.
fn url(rest: &str) -> String {
    format!("archive://{}{rest}", if cfg!(windows) { "C:" } else { "" })
}

fn place(file: &str, inner: &str) -> ArchivePath {
    ArchivePath::new(&disk(file), inner).unwrap()
}

fn read(text: &str) -> ArchivePath {
    ArchivePath::from_path(Path::new(text)).unwrap_or_else(|| panic!("{text}"))
}

#[test]
fn places_are_written_as_urls() {
    for (inner, text) in [
        ("photos/a.jpg", "/docs/pack.zip!/photos/a.jpg"),
        ("", "/docs/pack.zip!"),
        ("a b/100%.txt", "/docs/pack.zip!/a b/100%.txt"),
    ] {
        let place = place("/docs/pack.zip", inner);
        assert_eq!(place.to_string(), url(text));
        assert_eq!(read(&url(text)), place);
        assert_eq!(place.file(), disk("/docs/pack.zip"));
        assert_eq!(place.archive(), disk("/docs/pack.zip"));
        assert_eq!(place.inner(), inner);
        assert_eq!(place.is_root(), inner.is_empty());
    }
}

/// Whatever the folder, the archive and the item are called, a place reads back as it was, and no
/// two places are written alike: an `!` or `!/` in a name is never taken for the mark.
#[test]
fn every_name_survives_being_written_and_read() {
    let long = "x".repeat(255);
    let deep = format!("/{long}/{long}/{long}.zip");
    let files = [
        "/pack.zip",
        "/docs/pack.zip",
        "/new!/pack.zip",
        "/new!!/pack.zip",
        "/new/pack.zip!",
        "/new/pack.zip!!",
        "/a!b/pack!.zip",
        "/!/pack.zip",
        "/!",
        "/pack.zip!/pack.zip",
        "/100%25/a%21.zip",
        "/\u{645}\u{62c}\u{644}\u{62f}/\u{645}\u{644}\u{641}.zip",
        "/\u{1f600}\u{1f468}\u{200d}\u{1f469}/\u{1f4e6}.zip",
        "/archive:/a.zip",
        deep.as_str(),
    ];
    let inners = [
        "",
        "a.txt",
        "A.TXT",
        "new!/b!",
        "!/!",
        "in.zip!/b",
        "in.zip/b",
        "\u{5e9}\u{5dc}\u{5d5}\u{5dd}.txt",
        "\u{1f389}/\u{1f389}.png",
        long.as_str(),
    ];
    let mut texts = HashSet::new();
    for file in files {
        // A colon names no folder on Windows, where it can't be in the way either.
        if cfg!(windows) && file.contains(':') {
            continue;
        }
        for inner in inners {
            let place = place(file, inner);
            let text = place.to_string();
            assert_eq!(read(&text), place, "{text}");
            assert_eq!(place.file(), disk(file), "{text}");
            assert_eq!(place.inner(), inner, "{text}");
            assert!(texts.insert(text.clone()), "two places are written {text}");
            // Saved in the settings and read back.
            let saved = serde_json::to_string(&place.to_path()).unwrap();
            let loaded: PathBuf = serde_json::from_str(&saved).unwrap();
            assert_eq!(ArchivePath::from_path(&loaded), Some(place), "{text}");
        }
    }
}

/// What a listing's paths are made with, `Path::join`, and what takes them apart.
#[test]
fn std_paths_work_below_the_root() {
    let root = place("/new!/pack.zip", "").to_path();
    let item = root.join("photos!").join("a b.jpg");
    assert_eq!(read(item.to_str().unwrap()).inner(), "photos!/a b.jpg");
    assert_eq!(crate::site::canonical(item.clone()), item);
    assert_eq!(item.file_name().unwrap(), "a b.jpg");
    assert_eq!(item.parent(), Some(root.join("photos!").as_path()));
    assert_eq!(root.join("photos!").parent(), Some(root.as_path()));
    // Trailing and doubled separators, `.` and `..`, never above the root.
    for (typed, inner) in [
        ("/docs/pack.zip!/", ""),
        ("/docs/pack.zip!//photos//", "photos"),
        ("/docs/pack.zip!/./photos/../b", "b"),
        ("/docs/pack.zip!/../../b", "b"),
    ] {
        assert_eq!(read(&url(typed)), place("/docs/pack.zip", inner), "{typed}");
    }
}

#[test]
fn what_is_no_place_is_not_read_as_one() {
    let on_server = "archive://sftp://u@h/pack.zip!/a.txt";
    let one_mark = format!("archive://{}", url("/pack.zip!/a.txt"));
    for text in [
        "archive://",
        "archive://!",
        "archive://docs/pack.zip!",
        on_server,
        one_mark.as_str(),
        // No archive in it, or one without a name.
        &url("/docs/pack.zip"),
        &url("/docs/pack.zip!!/a.txt"),
        &url("/docs/!/a.txt"),
    ] {
        assert!(in_archive(Path::new(text)), "{text}");
        assert_eq!(ArchivePath::from_path(Path::new(text)), None, "{text}");
    }
    for other in ["archive:/x!", "archive", "sftp://h/a.zip!/b", ""] {
        assert!(!in_archive(Path::new(other)), "{other}");
        assert_eq!(ArchivePath::from_path(Path::new(other)), None, "{other}");
    }
    // An archive on a server or a phone isn't opened as a folder, nor is a folder without a name.
    for archive in ["sftp://u@h/pack.zip", "mtp://phone/a.zip", "pack.zip", "/"] {
        assert_eq!(ArchivePath::new(Path::new(archive), ""), None, "{archive}");
    }
}

/// An archive in an archive, and the folder that is only called like its mark.
#[test]
fn archives_in_archives_have_places_too() {
    let outer = place("/new!/outer.zip", "in!/b.7z");
    let root = outer.enter().unwrap();
    assert_eq!(
        root.to_string(),
        format!("archive://{}", url("/new!!/outer.zip!/in!!/b.7z!"))
    );
    let item = root.join("docs!/c.txt");
    assert_eq!(read(&item.to_string()), item);
    assert_eq!(item.archive(), outer.to_path());
    assert_eq!(item.file(), disk("/new!/outer.zip"));
    assert_eq!(item.inner(), "docs!/c.txt");
    assert_eq!(
        ArchivePath::new(&outer.to_path(), "docs!/c.txt"),
        Some(item.clone())
    );
    assert!(item.is_nested() && !outer.is_nested());

    let folder = place("/new!/outer.zip", "in!/b.7z!/docs!/c.txt");
    assert_ne!(folder, item);
    assert_ne!(folder.to_string(), item.to_string());
    assert_eq!(read(&folder.to_string()), folder);

    // Three deep, and only a file can be entered.
    let third = item.enter().unwrap().join("x");
    assert_eq!(read(&third.to_string()), third);
    assert_eq!(third.archive(), item.to_path());
    assert_eq!(root.enter(), None);

    assert_eq!(root.parent(), outer.to_path());
    assert_eq!(
        root.folder_above(),
        Some(place("/new!/outer.zip", "in!").to_path())
    );
    assert_eq!(root.name(), "b.7z");
    assert_eq!(item.shown(), disk("/new!/outer.zip/in!/b.7z/docs!/c.txt"));
}

#[test]
fn a_place_is_in_its_folder_and_a_root_in_its_archive() {
    let item = place("/docs/pack.zip", "photos/a.jpg");
    assert_eq!(item.name(), "a.jpg");
    assert_eq!(item.parent(), place("/docs/pack.zip", "photos").to_path());
    let root = place("/docs/pack.zip", "");
    assert_eq!(place("/docs/pack.zip", "photos").parent(), root.to_path());
    assert_eq!(root.name(), "pack.zip");
    assert_eq!(root.parent_inside(), None);
    // The archive file, and where Up goes.
    assert_eq!(root.parent(), disk("/docs/pack.zip"));
    assert_eq!(root.folder_above(), Some(disk("/docs")));
    assert_eq!(place("/pack.zip", "").folder_above(), Some(disk("/")));
    assert_eq!(holding_file(&item.to_path()), disk("/docs/pack.zip"));
    assert_eq!(holding_file(&disk("/docs")), disk("/docs"));
    assert_eq!(
        item.with_file(&disk("/new/pack.zip")),
        Some(place("/new/pack.zip", "photos/a.jpg"))
    );
}

/// [`crate::path`], which the app asks, knows places in archives.
#[test]
fn the_path_functions_take_places_in_archives() {
    use crate::path;
    let item = place("/docs/pack.zip", "photos/a.jpg").to_path();
    let photos = place("/docs/pack.zip", "photos").to_path();
    let root = place("/docs/pack.zip", "").to_path();
    assert_eq!(path::parent(&item), Some(photos.clone()));
    assert_eq!(path::parent(&root), Some(disk("/docs")));
    assert_eq!(path::leaf_name(&item).as_deref(), Some("a.jpg"));
    assert_eq!(path::leaf_name(&root).as_deref(), Some("pack.zip"));
    assert_eq!(path::shown_name(&root), "pack.zip");
    assert_eq!(
        Path::new(&path::shown_text(&item)),
        disk("/docs/pack.zip/photos/a.jpg")
    );
    assert_eq!(path::normalize(&photos.join("..")), root);

    let crumbs = path::breadcrumbs(&item);
    let on_disk = path::breadcrumbs(&disk("/docs/pack.zip/photos/a.jpg"));
    let labels = |crumbs: &[(String, PathBuf)]| -> Vec<String> {
        crumbs.iter().map(|(label, _)| label.clone()).collect()
    };
    assert_eq!(labels(&crumbs), labels(&on_disk), "read as any path");
    let last: Vec<&PathBuf> = crumbs.iter().rev().take(4).map(|(_, path)| path).collect();
    assert_eq!(last, [&item, &photos, &root, &disk("/docs")]);

    // Moves the other pane repeats stay in the archive.
    let step = path::path_move(&root, &photos).unwrap();
    let other = place("/backup/old.zip", "").to_path();
    let there = path::apply_move(&other, &step).unwrap();
    assert_eq!(
        crate::site::canonical(there.clone()),
        place("/backup/old.zip", "photos").to_path()
    );
    let up = path::path_move(&photos, &root).unwrap();
    assert_eq!(path::apply_move(&there, &up), Some(other.clone()));
    assert_eq!(path::apply_move(&other, &up), None, "never out of it");
}

/// An archive can hold both `a.txt` and `A.TXT`; the disk decides for the archive itself.
#[test]
fn places_compare_by_the_disk_and_then_as_written() {
    use crate::path::{is_within, key, same};
    let at = |file: &str, inner: &str| place(file, inner).to_path();
    assert!(!same(&at("/a.zip", "a.txt"), &at("/a.zip", "A.TXT")));
    assert_eq!(
        same(&at("/Docs/a.zip", "x"), &at("/docs/A.ZIP", "x")),
        cfg!(windows)
    );
    let item = at("/Docs/a.zip", "X/y.txt");
    assert_eq!(key(Path::new(&key(&item))), key(&item), "keys are stable");
    assert!(!same(&at("/a.zip", ""), &disk("/a.zip")));

    // In the folders of the archive, in the archive, and in what that is in.
    for outer in [
        at("/Docs/a.zip", "X"),
        at("/Docs/a.zip", ""),
        disk("/Docs/a.zip"),
        disk("/Docs"),
        disk("/"),
    ] {
        assert!(is_within(&item, &outer), "{}", outer.display());
        assert!(!is_within(&outer, &item), "{}", outer.display());
    }
    for outer in [
        at("/Docs/a.zip", "X/y"),
        at("/Docs/a.zip2", ""),
        disk("/Docs/a"),
        disk("/Other"),
    ] {
        assert!(!is_within(&item, &outer), "{}", outer.display());
    }
    let nested = place("/o.zip", "b.zip").enter().unwrap().join("c");
    assert!(is_within(&nested.to_path(), &at("/o.zip", "")));
    assert!(is_within(&nested.to_path(), &at("/o.zip", "b.zip")));
    assert!(is_within(&nested.to_path(), &disk("/o.zip")));
}

/// Typed in the path bar while the pane is in an archive: names and paths as they are shown.
#[test]
fn typed_paths_lead_from_the_place_shown() {
    let here = place("/docs/pack.zip", "photos").to_path();
    let typed = |text: &str| crate::path::resolve_input(&here, text);
    let at = |inner: &str| Some(place("/docs/pack.zip", inner).to_path());
    assert_eq!(typed("2026"), at("photos/2026"));
    assert_eq!(typed("2026/may"), at("photos/2026/may"));
    assert_eq!(typed(".."), at(""));
    assert_eq!(typed("../.."), Some(disk("/docs")));
    assert_eq!(typed("../../other"), Some(disk("/docs/other")));
    let shown = crate::path::shown_text(&here);
    assert_eq!(typed(&shown), at("photos"));
    let trailing = format!("\"{shown}{MAIN_SEPARATOR_STR}\"");
    assert_eq!(typed(&trailing), at("photos"));
    let other = crate::path::shown_text(&disk("/docs/pack.zip/docs"));
    assert_eq!(typed(&other), at("docs"));
    let beside = disk("/docs/pack.zip2");
    assert_eq!(typed(&beside.to_string_lossy()), Some(beside));
    assert_eq!(typed("sftp://h/x"), Some(PathBuf::from("sftp://h/x")));
    assert_eq!(typed("  "), None);
    // The canonical form works from anywhere; what only looks like it is no name in this folder.
    let home = disk("/home");
    let from_home = |text: &str| crate::path::resolve_input(&home, text);
    assert_eq!(from_home(&url("/docs/pack.zip!/photos/")), at("photos"));
    assert_eq!(
        from_home("archive://docs"),
        Some(PathBuf::from("archive://docs"))
    );

    // From an archive in an archive, out of it a level at a time.
    let nested = place("/docs/pack.zip", "in/b.7z").enter().unwrap();
    let deep = nested.join("x").to_path();
    let typed = |text: &str| crate::path::resolve_input(&deep, text);
    assert_eq!(typed("y"), Some(nested.join("x/y").to_path()));
    assert_eq!(typed(".."), Some(nested.to_path()));
    assert_eq!(typed("../.."), at("in"));
}

/// A shown path typed from anywhere else: the disk says which of its names is an archive.
#[test]
fn shown_paths_are_found_in_the_archive_that_is_there() {
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    let fs = FakeFs::new();
    fs.insert_dir(disk("/docs"), vec![file("pack.zip"), file("notes.txt")]);
    // A folder called like an archive, with one in it.
    fs.insert_dir(disk("/docs/old.zip"), vec![file("real.zip")]);
    fs.insert_dir(
        place("/docs/pack.zip", "in").to_path(),
        vec![file("b.7z"), file("c.txt")],
    );
    let find = |path: &str| ArchivePath::find(&*fs, &disk(path));
    assert_eq!(
        find("/docs/pack.zip/photos"),
        Some(place("/docs/pack.zip", "photos"))
    );
    assert_eq!(find("/docs/pack.zip"), Some(place("/docs/pack.zip", "")));
    assert_eq!(
        find("/docs/old.zip/real.zip/x"),
        Some(place("/docs/old.zip/real.zip", "x"))
    );
    assert_eq!(
        find("/docs/pack.zip/in/b.7z/x"),
        place("/docs/pack.zip", "in/b.7z")
            .enter()
            .map(|root| root.join("x"))
    );
    for none in ["/docs/notes.txt", "/docs/old.zip", "/docs", "/gone/a.zip/b"] {
        assert_eq!(find(none), None, "{none}");
    }
    assert!(fs.stat(&disk("/docs/pack.zip")).is_ok());
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn windows_spellings_of_the_archive_file() {
    for (file, text) in [
        (r"C:\docs\pack.zip", "archive://C:/docs/pack.zip!"),
        ("C:/docs//pack.zip", "archive://C:/docs/pack.zip!"),
        (r"\\?\C:\docs\pack.zip", "archive://C:/docs/pack.zip!"),
        (r"D:\pack.zip", "archive://D:/pack.zip!"),
        (r"\\nas\docs\pack.zip", "archive:////nas/docs/pack.zip!"),
        (
            r"\\?\UNC\nas\docs\new!\pack.zip",
            "archive:////nas/docs/new!!/pack.zip!",
        ),
    ] {
        let place = ArchivePath::new(Path::new(file), "").unwrap();
        assert_eq!(place.to_string(), text);
        assert_eq!(read(text), place);
        let joined = format!(r"{}\photos\a.jpg", text.replace('/', r"\"));
        assert_eq!(read(&joined), place.join("photos/a.jpg"), "{joined}");
    }
    let share = read("archive:////nas/docs/pack.zip!/a/b");
    assert_eq!(share.shown(), Path::new(r"\\nas\docs\pack.zip\a\b"));
    assert_eq!(
        read("archive:////nas/docs/pack.zip!").folder_above(),
        Some(PathBuf::from(r"\\nas\docs\"))
    );
    // A drive or a share is no archive.
    for root in [r"C:\", "C:", r"\\nas\docs", r"\\nas"] {
        assert_eq!(ArchivePath::new(Path::new(root), ""), None, "{root}");
    }
}

/// What a name on Linux may hold that Windows takes for a separator.
#[test]
#[cfg_attr(windows, ignore = "written with Linux paths")]
fn a_backslash_is_part_of_a_linux_name() {
    let place = ArchivePath::new(Path::new(r"/home/a\b/pack.zip"), r"c\d/e").unwrap();
    assert_eq!(place.to_string(), r"archive:///home/a\b/pack.zip!/c\d/e");
    assert_eq!(read(&place.to_string()), place);
    assert_eq!(place.name(), "e");
    assert_eq!(place.parent_inside().unwrap().name(), r"c\d");
}
