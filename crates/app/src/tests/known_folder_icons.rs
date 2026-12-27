// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the user's special folders (Desktop, Downloads, Documents, Pictures, Music,
//! Videos) are drawn with Arke's own icon for them, wherever they are, in every view (#915).

use super::*;
use crate::theme;

const KINDS: [KnownFolder; 6] = [
    KnownFolder::Desktop,
    KnownFolder::Downloads,
    KnownFolder::Documents,
    KnownFolder::Pictures,
    KnownFolder::Music,
    KnownFolder::Videos,
];

/// The known folder icon the item `name` was drawn with in the last frame, if any.
fn known_icon(cx: &mut VisualTestContext, name: &str) -> Option<KnownFolder> {
    KINDS.into_iter().find(|kind| {
        let id: &'static str = format!("known-icon:{name}:{kind:?}").leak();
        cx.debug_bounds(id).is_some()
    })
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Draws until the item `name` shows `want` (`None`: no known folder icon), or fails.
fn wait_for_icon(cx: &mut VisualTestContext, name: &str, want: Option<KnownFolder>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        draw(cx);
        let got = known_icon(cx, name);
        if got == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{name}: drawn with {got:?}, expected {want:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn folder(name: &str, attributes: u32) -> Entry {
    Entry::new(name, EntryKind::Dir, 0, None, attributes)
}

/// `desktop.ini` text as Windows writes it: UTF-16 with a byte order mark.
fn utf16(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    bytes
}

/// A shell whose places add these known folders to the fake's Desktop.
fn shell_with(places: &[(&str, KnownFolder)]) -> Arc<FakeShell> {
    let shell = Arc::new(FakeShell::default());
    shell
        .extra_places
        .lock()
        .extend(places.iter().map(|&(path, kind)| Place {
            label: format!("{kind:?}"),
            path: PathBuf::from(path),
            kind: PlaceKind::Folder(kind),
        }));
    shell
}

/// The current user's known folders, found by path among the places, get Arke's icon for them in
/// Details and in the icons view, in the standard place and moved to another drive (where nothing
/// is read for them at all); a folder merely named like one doesn't. In the icons view they don't
/// show the pictures they hold (#324), and one the user gave an icon of their own keeps it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_user_s_known_folders_get_their_own_icon_where_they_are(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\Users\kf915",
        vec![
            folder("Downloads", 0x10),
            folder("Music", 0x11),
            folder("Pictures", 0x10),
            folder("Plain", 0x10),
            folder("Videos", 0x10),
        ],
    );
    fs.insert_dir(r"C:\Users\kf915\Pictures", vec![file("a.png", 100)]);
    fs.set_content(r"C:\Users\kf915\Pictures\a.png", png_bytes(60, 40));
    fs.insert_dir(r"C:\Users\kf915\Plain", vec![file("a.png", 100)]);
    fs.set_content(r"C:\Users\kf915\Plain\a.png", png_bytes(60, 40));
    fs.set_content(
        r"C:\Users\kf915\Music\desktop.ini",
        utf16("[.ShellClassInfo]\r\nIconResource=note.ico,0\r\n"),
    );
    fs.insert_dir(r"D:\", vec![folder("Other", 0x10), folder("文档", 0x10)]);
    let shell = shell_with(&[
        (r"C:\Users\kf915\Downloads", KnownFolder::Downloads),
        (r"C:\Users\kf915\Music", KnownFolder::Music),
        (r"C:\Users\kf915\Pictures", KnownFolder::Pictures),
        (r"D:\文档", KnownFolder::Documents),
    ]);
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\Users\kf915");
    wait_until(cx, &view, "load", loaded(r"C:\Users\kf915"));
    wait_until(cx, &view, "places", |v| v.places.len() > 1);

    // Details.
    wait_for_icon(cx, "Downloads", Some(KnownFolder::Downloads));
    wait_for_icon(cx, "Pictures", Some(KnownFolder::Pictures));
    assert_eq!(known_icon(cx, "Videos"), None, "not one of the user's");
    assert_eq!(known_icon(cx, "Plain"), None);
    // The icon the user picked for their Music folder wins.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !loaded_media(&view, cx).contains(&(
        PathBuf::from(r"C:\Users\kf915\Music"),
        MediaKind::FolderIcon,
    )) {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        draw(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    wait_for_icon(cx, "Music", None);

    // Large icons: the same icons, at the tile's size, and no pictures for the known folder.
    cx.simulate_keystrokes("ctrl-shift-2");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !crate::media::FOLDER_PICTURE_READS
        .lock()
        .contains(&PathBuf::from(r"C:\Users\kf915\Plain"))
    {
        assert!(Instant::now() < deadline, "the plain folder's pictures");
        draw(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Time for a read asked for in the same frame to happen too.
    for _ in 0..20 {
        draw(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    wait_for_icon(cx, "Downloads", Some(KnownFolder::Downloads));
    wait_for_icon(cx, "Pictures", Some(KnownFolder::Pictures));
    assert!(
        !crate::media::FOLDER_PICTURE_READS
            .lock()
            .contains(&PathBuf::from(r"C:\Users\kf915\Pictures")),
        "a known folder's pictures aren't read"
    );
    let icon = cx
        .debug_bounds("known-icon:Downloads:Downloads")
        .expect("drawn");
    assert!(
        icon.size.width > theme::icon() * 2.,
        "a tile's icon, not a row's: {icon:?}"
    );

    // Moved to another drive.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"D:\"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load D", loaded(r"D:\"));
    wait_for_icon(cx, "文档", Some(KnownFolder::Documents));
    assert_eq!(known_icon(cx, "Other"), None);
}

/// Folders of another profile or an old install are known by what Windows wrote in their
/// `desktop.ini`: the icon of Windows 11 (`IconResource`) or of older Windows (`IconFile`), or,
/// with no icon named, the name. A Windows icon Arke has no icon for, an icon the user picked,
/// and a folder Windows doesn't read a `desktop.ini` for keep what they showed before. Windows'
/// own icons are never loaded.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini and Windows paths")]
fn desktop_ini_tells_windows_own_folders_apart(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let dir = r"C:\old915\Users\bob";
    fs.insert_dir(
        dir,
        vec![
            folder("Covers", 0x11),
            folder("Docs", 0x11),
            folder("Downloads", 0x11),
            folder("Named", 0x14),
            folder("Plain", 0x10),
            folder("Saved", 0x11),
        ],
    );
    let ini = |name: &str, text: &str| {
        fs.set_content(format!(r"{dir}\{name}\desktop.ini"), utf16(text));
    };
    ini(
        "Downloads",
        concat!(
            "[.ShellClassInfo]\r\n",
            "IconResource=%SystemRoot%\\system32\\imageres.dll,-184\r\n",
            "LocalizedResourceName=@%SystemRoot%\\system32\\shell32.dll,-21798\r\n",
        ),
    );
    ini(
        "Docs",
        "[.ShellClassInfo]\r\nIconFile=%SystemRoot%\\system32\\shell32.dll\r\nIconIndex=-235\r\n",
    );
    ini(
        "Named",
        "[.ShellClassInfo]\r\nLocalizedResourceName=@shell32.dll,-21791\r\n",
    );
    ini(
        "Covers",
        "[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n",
    );
    ini(
        "Saved",
        "[.ShellClassInfo]\r\nIconResource=%SystemRoot%\\system32\\imageres.dll,-186\r\n",
    );
    ini(
        "Plain",
        "[.ShellClassInfo]\r\nIconResource=%SystemRoot%\\system32\\imageres.dll,-184\r\n",
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));

    wait_for_icon(cx, "Downloads", Some(KnownFolder::Downloads));
    wait_for_icon(cx, "Docs", Some(KnownFolder::Documents));
    wait_for_icon(cx, "Named", Some(KnownFolder::Videos));
    let custom = (
        PathBuf::from(format!(r"{dir}\Covers")),
        MediaKind::FolderIcon,
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !loaded_media(&view, cx).contains(&custom) {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        draw(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    for name in ["Covers", "Saved", "Plain"] {
        assert_eq!(known_icon(cx, name), None, "{name}");
    }
    let asked = shell.resource_icons.lock().clone();
    let cover = PathBuf::from(format!(r"{dir}\Covers\cover.ico"));
    assert!(asked.iter().any(|(file, ..)| *file == cover), "{asked:?}");
    assert!(
        asked
            .iter()
            .all(|(file, ..)| !file.starts_with(r"C:\Windows")),
        "Windows' own icons aren't loaded: {asked:?}"
    );

    // Extra large icons: still Arke's icons.
    cx.simulate_keystrokes("ctrl-shift-1");
    wait_for_icon(cx, "Downloads", Some(KnownFolder::Downloads));
    wait_for_icon(cx, "Docs", Some(KnownFolder::Documents));
}
