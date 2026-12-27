// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: icons and thumbnails.

use super::*;

/// A drive letter first seen when it was no local disk (nothing plugged in there, or still
/// mounting) gets thumbnails once a disk comes there: drives coming or going have each letter
/// asked again (#1380). Until then it keeps what it was.
#[gpui::test]
#[cfg(windows)]
fn a_disk_plugged_in_later_gets_thumbnails(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\x", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\x");
    wait_until(cx, &view, "load", loaded(r"C:\x"));
    let usb = Path::new(r"E:\photos");
    let ask = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let store = crate::media::MediaStore::existing(cx).expect("the store");
            store.update(cx, |store, _| {
                (store.media_allowed(usb), store.known_remote(usb))
            })
        })
    };
    let wait_for = |cx: &mut VisualTestContext, want: (bool, bool), what: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while ask(cx) != want {
            assert!(Instant::now() < deadline, "{what}: {:?}", ask(cx));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(cx, (false, true), "asked before anything was plugged in");
    shell.local_disks.lock().push(PathBuf::from(r"E:\"));
    cx.update(|_, cx| crate::media::MediaStore::drives_changed(cx));
    assert_eq!(ask(cx), (false, true), "as it was until the answer comes");
    wait_for(cx, (true, false), "asked again once a disk came");
}

/// A program's or a shortcut's own icon is as big as a thumbnail in the icons view, and as big as
/// its name leaves room for on the photo wall (#2315, #2441); a shortcut's has no second arrow.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_files_own_icon_fills_its_tile(cx: &mut TestAppContext) {
    for name in ["app.exe", "game.lnk"] {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\x", vec![file(name, 1)]);
        let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\x");
        wait_until(cx, &view, "load", loaded(r"C:\x"));
        let icon = |cx: &mut VisualTestContext| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                crate::explorer::drawn::take();
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                if let Some(icon) = cx.debug_bounds("file-icon") {
                    let drawn = crate::explorer::drawn::take();
                    assert!(
                        drawn.iter().all(|(_, marks)| !marks.contains("link arrow")),
                        "{name}: {drawn:?}"
                    );
                    break icon;
                }
                assert!(Instant::now() < deadline, "{name}: its icon is drawn");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        view.update(cx, |v, cx| {
            v.pick_view_mode(crate::explorer::ViewMode::Icons, cx);
        });
        let shown = icon(cx);
        let tile = cx.debug_bounds("tile-visual-0").expect("the tile");
        assert_eq!(shown, tile, "{name}");

        view.update(cx, |v, cx| {
            v.pick_view_mode(crate::explorer::ViewMode::Photos, cx);
        });
        cx.run_until_parked();
        let shown = icon(cx);
        let tile = cx.debug_bounds("photo-0").expect("the tile");
        let caption = cx
            .debug_bounds("photo-name")
            .expect("its name shows without the mouse over it");
        assert!(
            tile.contains(&shown.origin) && shown.bottom() <= caption.top(),
            "{name}: {shown:?} over {caption:?} on {tile:?}"
        );
        assert!(
            shown.size.width > tile.size.width * 0.75,
            "{name}: {shown:?} on {tile:?}"
        );
    }
}

/// Types the theme has no icon for (a CAD drawing) get Windows' icon for the type, asked once
/// per extension and also on a network share, where file icons and thumbnails aren't loaded.
/// Types no program registered keep the theme icon; known ones never ask.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn unknown_types_get_the_registered_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let cad = vec![
        file("floor.dwg", 100),
        file("roof.DWG", 100),
        file("data.qqq", 100),
        file("notes.txt", 100),
        file("app.exe", 100),
    ];
    fs.insert_dir(r"C:\cad", cad.clone());
    fs.insert_dir(r"\\nas\share\cad", cad);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\cad");
    wait_until(cx, &view, "load", loaded(r"C:\cad"));
    let dwg = (PathBuf::from("*.dwg"), MediaKind::SystemIcon);
    let exe = (PathBuf::from(r"C:\cad\app.exe"), MediaKind::SystemIcon);
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != [exe.clone(), dwg.clone()] {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.type_icons.lock().clone();
    asked.sort();
    assert_eq!(
        asked,
        ["dwg", "qqq"],
        "once per type; never for .txt or .exe"
    );
    let sizes = shell.type_icon_sizes.lock().clone();
    assert_eq!(sizes.len(), 2);
    assert!(
        sizes.iter().all(|px| (16..=64).contains(px)),
        "asked at the drawn size, not the largest: {sizes:?}"
    );

    // A network share, with pictures off there: the type icon is already there; no file icon is
    // loaded.
    set_network_thumbnails(cx, false);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\nas\share\cad"), NavKind::New, cx);
    });
    wait_until(cx, &view, "share", loaded(r"\\nas\share\cad"));
    let icons = view.update(cx, |v, cx| {
        let len = v.view().map_or(0, |e| e.len());
        let entries: Vec<_> = (0..len)
            .filter_map(|i| v.view().and_then(|e| e.get(i).cloned()))
            .collect();
        v.media_for(&entries, 0..len, false, cx)
    });
    let names: Vec<String> = view.update(cx, |v, _| {
        let len = v.view().map_or(0, |e| e.len());
        (0..len)
            .filter_map(|i| v.view().and_then(|e| e.get(i).map(|e| e.name.to_string())))
            .collect()
    });
    let with_icon: Vec<&str> = names
        .iter()
        .zip(&icons)
        .filter(|(_, icon)| icon.is_some())
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(with_icon, ["floor.dwg", "roof.DWG"]);
    assert_eq!(shell.type_icons.lock().len(), 2, "not asked again");
    assert_eq!(
        shell.icons.lock().as_slice(),
        [PathBuf::from(r"C:\cad\app.exe")],
        "no file icon on the share"
    );
}

/// A type whose registered icon is the file itself (`DefaultIcon` `%1`) has no icon by extension
/// (Windows gives the blank document), so each file is asked for its own, like `.ico`. Other
/// unknown types keep one shared icon per extension. The registry is read off the UI thread, so
/// until the answer is in the type icon stays; an online-only cloud file is never read.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn per_file_icon_types_are_asked_per_file() {
    let dir = Path::new(r"C:\cad");
    let (tx, rx) = flume::unbounded::<()>();
    let caller = std::thread::current().id();
    crate::type_facts::OWN_ICON.start(
        move |ext| {
            assert_ne!(
                std::thread::current().id(),
                caller,
                "read on the asking thread"
            );
            ext == "dwf"
        },
        move || {
            let _ = tx.send(());
        },
    );
    let key = |name: &str, attributes: u32| {
        let entry = Entry::new(name, EntryKind::File, 10, None, attributes);
        MediaKey::sized(dir, &entry, None).unwrap()
    };
    assert_eq!(
        key("plan.dwf", 0).path,
        PathBuf::from("*.dwf"),
        "not known yet"
    );
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let per_file = key("plan.dwf", 0);
    assert_eq!(per_file.path, PathBuf::from(r"C:\cad\plan.dwf"));
    assert_eq!(per_file.kind, MediaKind::SystemIcon);
    assert_eq!(key("plan.dwg", 0).path, PathBuf::from("*.dwg"));
    // Online-only (recall on data access): reading it would download it, so the type icon.
    assert_eq!(key("plan.dwf", 0x40_0000).path, PathBuf::from("*.dwf"));
    let online = Entry::new("plan.dwf", EntryKind::File, 10, None, 0x40_0000);
    assert!(MediaKey::type_icon(&online).is_some());
    // No type icon to show where file icons aren't loaded (network shares): the theme icon stays.
    assert!(MediaKey::type_icon(&file("plan.dwf", 10)).is_none());
    assert!(MediaKey::type_icon(&file("plan.dwg", 10)).is_some());
}

/// A PNG that is only a header claiming `w`×`h` RGBA pixels: valid, but far too big to decode.
pub(super) fn png_claiming(w: u32, h: u32) -> Vec<u8> {
    fn crc(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&crc(&ihdr).to_be_bytes());
    // The decoder reads the header up to the first image data, so there must be some.
    for chunk in [&b"IDAT"[..], &b"IEND"[..]] {
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(&crc(chunk).to_be_bytes());
    }
    out
}

/// An image whose header claims more pixels than Arke decodes (#824), whose file is over its size
/// limit, or that its decoder doesn't know (#751) gets Windows' thumbnail; one Windows has none
/// for either is asked about once.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn images_arke_cant_decode_ask_windows(cx: &mut TestAppContext) {
    let big = arke_core::filetype::MAX_THUMBNAIL_SOURCE + 1;
    let key = MediaKey::sized(Path::new(r"C:\pics824"), &file("scan.png", big), Some(192))
        .expect("a key for an oversized image");
    assert_eq!(key.kind, MediaKind::Video);

    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\pics824",
        vec![
            file("broken.png", 100),
            file("huge.png", 100),
            file("print.tif", 100),
        ],
    );
    fs.set_content(r"C:\pics824\huge.png", png_claiming(40_000, 40_000));
    for name in ["broken.png", "print.tif"] {
        fs.set_content(
            format!(r"C:\pics824\{name}"),
            b"nothing Arke knows".to_vec(),
        );
    }
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pics824");
    wait_until(cx, &view, "load", loaded(r"C:\pics824"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\pics824\huge.png"), MediaKind::Video),
        (PathBuf::from(r"C:\pics824\print.tif"), MediaKind::Video),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected || shell.video_thumbs.lock().len() < 3 {
        assert!(
            Instant::now() < deadline,
            "fallback not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    draw_frames(cx, 20);
    assert_eq!(shell.video_thumbs.lock().len(), 3, "each is asked for once");
}

/// A phone's photos and videos show the small pictures the phone has of them (#1009): no file is
/// read, other files aren't asked about, and one without a picture is asked about once.
#[gpui::test]
fn a_phones_photos_show_its_own_pictures(cx: &mut TestAppContext) {
    const CAMERA: &str = "mtp://phone/Internal/DCIM";
    let fs = FakeFs::new();
    fs.insert_dir(
        CAMERA,
        vec![
            file("a.jpg", 100),
            file("b.mp4", 100),
            file("none.heic", 100),
            file("notes.txt", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), CAMERA);
    wait_until(cx, &view, "load", loaded(CAMERA));
    draw_frames(cx, 5);
    assert!(shell.device_thumbs.lock().is_empty(), "not in Details");
    cx.simulate_keystrokes("ctrl-shift-2");
    let camera = Path::new(CAMERA);
    let expected = vec![
        (camera.join("a.jpg"), MediaKind::Device),
        (camera.join("b.mp4"), MediaKind::Device),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected || shell.device_thumbs.lock().len() < 3 {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        draw_frames(cx, 1);
    }
    draw_frames(cx, 20);
    assert_eq!(shell.device_thumbs.lock().len(), 3);
    assert!(shell.video_thumbs.lock().is_empty());
}

/// Grid view: thumbnails for local images, system icons only for .exe. One hung image doesn't
/// block other thumbnails or input.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn grid_view_loads_thumbnails_and_icons_without_blocking(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\pics",
        vec![
            file("a.png", 100),
            file("b.png", 100),
            file("stuck.png", 100),
            file("app.exe", 100),
            file("notes.txt", 100),
        ],
    );
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    fs.set_content(r"C:\pics\stuck.png", png_bytes(10, 10));
    fs.hang(r"C:\pics\stuck.png");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\pics");
    wait_until(cx, &view, "load", loaded(r"C:\pics"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\pics\a.png"), MediaKind::Thumbnail),
        (PathBuf::from(r"C:\pics\app.exe"), MediaKind::SystemIcon),
        (PathBuf::from(r"C:\pics\b.png"), MediaKind::Thumbnail),
    ];
    // A system icon is loaded per drawn size: the Details view's and the grid's both stay.
    let loaded_once = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        let mut media = loaded_media(view, cx);
        media.dedup();
        media
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_once(&view, cx) != expected {
        assert!(
            Instant::now() < deadline,
            "thumbnails not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut icons = shell.icons.lock().clone();
    icons.dedup();
    assert_eq!(
        icons,
        [PathBuf::from(r"C:\pics\app.exe")],
        "only .exe/.lnk/.ico should get system icons"
    );

    // The hung image is still loading; grid keyboard navigation works as usual.
    view.update(cx, |v, _| assert!(v.measured.grid_cols > 1));
    cx.simulate_keystrokes("home right");
    assert_eq!(view.update(cx, |v, _| v.cursor), Some(1));
    cx.simulate_keystrokes("down");
    assert_eq!(
        view.update(cx, |v, _| v.cursor),
        Some(4),
        "down a row past the end should stop at the last item"
    );
    cx.simulate_keystrokes("ctrl-shift-6 down");
    assert_eq!(
        view.update(cx, |v, _| v.view_mode),
        crate::explorer::ViewMode::Details
    );
    fs.release_all();
}

/// A `.ts` file is a recording (MPEG transport stream) or TypeScript: in the grid only the one
/// whose first bytes are a transport stream's asks Windows for a frame (D703).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn grid_view_tells_ts_recordings_from_typescript(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let mut stream = vec![0xff; 4 * 188];
    for packet in 0..4 {
        stream[packet * 188] = 0x47;
    }
    let source = "export const answer = 42;\n".repeat(40).into_bytes();
    fs.insert_dir(
        r"C:\rec703",
        vec![
            file("app.ts", source.len() as u64),
            file("tv.ts", stream.len() as u64),
        ],
    );
    fs.set_content(r"C:\rec703\app.ts", source);
    fs.set_content(r"C:\rec703\tv.ts", stream);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\rec703");
    wait_until(cx, &view, "load", loaded(r"C:\rec703"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![(PathBuf::from(r"C:\rec703\tv.ts"), MediaKind::Video)];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected {
        assert!(
            Instant::now() < deadline,
            "recording's frame not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        *shell.video_thumbs.lock(),
        [PathBuf::from(r"C:\rec703\tv.ts")],
        "TypeScript isn't sent to Windows"
    );
}

/// Office documents get Windows' thumbnail in the grid, as in File Explorer; one Windows has none
/// for keeps its icon.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn grid_view_shows_office_thumbnails(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![
            file("broken.docx", 100),
            file("budget.xlsx", 100),
            file("notes.txt", 100),
            file("report.docx", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\docs");
    wait_until(cx, &view, "load", loaded(r"C:\docs"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\docs\budget.xlsx"), MediaKind::Video),
        (PathBuf::from(r"C:\docs\report.docx"), MediaKind::Video),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected || shell.video_thumbs.lock().len() < 3 {
        assert!(
            Instant::now() < deadline,
            "office thumbnails not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.video_thumbs.lock().clone();
    asked.sort();
    asked.dedup();
    assert_eq!(
        asked,
        [
            PathBuf::from(r"C:\docs\broken.docx"),
            PathBuf::from(r"C:\docs\budget.xlsx"),
            PathBuf::from(r"C:\docs\report.docx"),
        ],
        "documents only"
    );
}

/// A type the theme has no icon for but Windows has a thumbnail provider for (found out in the
/// background, once per extension) gets Windows' thumbnail in the grid; one the provider made none
/// for goes back to the type's icon. Types without a provider are never sent to Windows.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn types_with_a_thumbnail_handler_ask_windows(cx: &mut TestAppContext) {
    let caller = std::thread::current().id();
    crate::type_facts::THUMBNAILS.start(
        move |ext| {
            assert_ne!(
                std::thread::current().id(),
                caller,
                "registry read on the asking thread"
            );
            ext == "tmbx"
        },
        || {},
    );
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\handlers",
        vec![
            file("broken.tmbx", 100),
            file("drawing.tmbx", 100),
            file("notes.qqq", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\handlers");
    wait_until(cx, &view, "load", loaded(r"C:\handlers"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![(PathBuf::from(r"C:\handlers\drawing.tmbx"), MediaKind::Video)];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected || shell.video_thumbs.lock().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "handler thumbnails not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.video_thumbs.lock().clone();
    asked.sort();
    asked.dedup();
    assert_eq!(
        asked,
        [
            PathBuf::from(r"C:\handlers\broken.tmbx"),
            PathBuf::from(r"C:\handlers\drawing.tmbx"),
        ],
        "only the type with a handler"
    );
    // The file Windows made nothing for shows the type's icon from now on.
    let broken = MediaKey::sized(
        Path::new(r"C:\handlers"),
        &file("broken.tmbx", 100),
        Some(192),
    )
    .expect("a key");
    assert_eq!(broken.kind, MediaKind::SystemIcon);
}

/// An online-only cloud file (#1317) that would have a picture once downloaded asks the shell for
/// its cloud thumbnail instead of being read (reading downloads it); one the shell has none for
/// shows its type's icon and isn't asked again. Without thumbnails (Details) it isn't asked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn online_only_files_ask_for_their_cloud_thumbnail(cx: &mut TestAppContext) {
    const ONLINE: u32 = 0x400 | 0x40_0000;
    let online = |name: &str| Entry::new(name, EntryKind::File, 5_000_000, None, ONLINE);
    let dir = Path::new(r"C:\OneDrive\pics");
    let key = |entry: &Entry, px| MediaKey::sized(dir, entry, px);
    assert_eq!(
        key(&online("trip.jpg"), Some(192)).map(|k| k.kind),
        Some(MediaKind::Cloud)
    );
    assert_eq!(
        key(&online("clip.mp4"), Some(192)).map(|k| k.kind),
        Some(MediaKind::Cloud)
    );
    assert_ne!(
        key(&online("trip.jpg"), None).map(|k| k.kind),
        Some(MediaKind::Cloud),
        "no thumbnails in Details"
    );
    assert_ne!(
        key(&online("notes.txt"), Some(192)).map(|k| k.kind),
        Some(MediaKind::Cloud),
        "no picture once downloaded either"
    );

    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\OneDrive\pics",
        vec![
            online("later.jpg"),
            online("trip.jpg"),
            online("uncached.jpg"),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\OneDrive\pics");
    wait_until(cx, &view, "load", loaded(r"C:\OneDrive\pics"));
    cx.simulate_keystrokes("ctrl-shift-2");
    let trip = PathBuf::from(r"C:\OneDrive\pics\trip.jpg");
    let uncached = PathBuf::from(r"C:\OneDrive\pics\uncached.jpg");
    let later = PathBuf::from(r"C:\OneDrive\pics\later.jpg");
    let deadline = Instant::now() + Duration::from_secs(20);
    // One on its way is asked for again until it is there (#1626).
    while loaded_media(&view, cx)
        != [
            (later.clone(), MediaKind::Cloud),
            (trip.clone(), MediaKind::Cloud),
        ]
        || !shell.cloud_thumbs.lock().contains(&uncached)
    {
        cx.executor().advance_clock(Duration::from_millis(100));
        assert!(
            Instant::now() < deadline,
            "cloud thumbnails not asked: {:?} {:?}",
            loaded_media(&view, cx),
            shell.cloud_thumbs.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shell.video_thumbs.lock().is_empty(),
        "never through the providers that read the file"
    );
    let asked = shell.cloud_thumbs.lock().clone();
    assert_eq!(asked.iter().filter(|p| **p == later).count(), 3);
    assert_eq!(asked.iter().filter(|p| **p == uncached).count(), 1);
    // The one with none: its type's icon from now on.
    assert_ne!(
        key(&online("uncached.jpg"), Some(192)).map(|k| k.kind),
        Some(MediaKind::Cloud)
    );
}

/// A shortcut to a picture shows the picture's own thumbnail, with the shortcut arrow drawn over
/// it, as File Explorer does (#1660). Only a target on a fixed disk is looked at: one on a
/// removable drive or a share, which may be asleep or gone, keeps the shortcut's icon and is never
/// touched on the way to finding out; so do an online-only file and a folder.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_to_a_picture_shows_its_thumbnail_with_the_arrow(cx: &mut TestAppContext) {
    let desk = r"C:\desk1660";
    let png = png_bytes(400, 300);
    let picture = |name: &str, attributes| {
        Entry::new(name, EntryKind::File, png.len() as u64, None, attributes)
    };
    let fs = FakeFs::new();
    // In the order they are read: the last is the one that has a thumbnail, so by the time it is
    // there every other has been answered.
    let links = [
        "a-stick.lnk",
        "b-share.lnk",
        "c-folder.lnk",
        "d-cloud.lnk",
        "e-poster.lnk",
    ];
    fs.insert_dir(desk, links.iter().map(|name| file(name, 300)).collect());
    fs.insert_dir(
        r"C:\art1660",
        vec![picture("poster.png", 0), picture("cloud.png", 0x40_0000)],
    );
    fs.insert_dir(r"E:\stick1660", vec![picture("p.png", 0)]);
    fs.insert_dir(r"\\nas\share", vec![picture("p.png", 0)]);
    fs.set_content(r"C:\art1660\poster.png", png.clone());
    let shell = Arc::new(FakeShell::default());
    let target = |link: &str, target: &str, folder: bool| {
        (Path::new(desk).join(link), PathBuf::from(target), folder)
    };
    shell.shortcuts.lock().extend([
        target("a-stick.lnk", r"E:\stick1660\p.png", false),
        target("b-share.lnk", r"\\nas\share\p.png", false),
        target("c-folder.lnk", r"C:\art1660", true),
        target("d-cloud.lnk", r"C:\art1660\cloud.png", false),
        target("e-poster.lnk", r"C:\art1660\poster.png", false),
    ]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), desk);
    wait_until(cx, &view, "load", loaded(desk));
    cx.simulate_keystrokes("ctrl-shift-2");
    let poster = (
        PathBuf::from(r"C:\art1660\poster.png"),
        MediaKind::Thumbnail,
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !loaded_media(&view, cx).contains(&poster) {
        assert!(
            Instant::now() < deadline,
            "the shortcut shows no thumbnail of its target: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Drawn with the arrow, and only that one: the others keep the icon, which has its own.
    let arrows = loop {
        crate::explorer::drawn::take();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let arrows: Vec<String> = crate::explorer::drawn::take()
            .into_iter()
            .filter(|(_, marks)| marks.contains("link arrow"))
            .map(|(name, _)| name)
            .collect();
        if !arrows.is_empty() || Instant::now() >= deadline {
            break arrows;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(arrows, ["e-poster.lnk"]);
    let loaded = loaded_media(&view, cx);
    assert!(
        loaded
            .iter()
            .all(|(path, _)| !path.starts_with(r"E:\") && !path.starts_with(r"\\")),
        "nothing read from the other drive or the share: {loaded:?}"
    );
    assert!(
        loaded
            .iter()
            .all(|(path, _)| path.as_path() != Path::new(r"C:\art1660\cloud.png")),
        "an online-only target has no thumbnail: {loaded:?}"
    );
    let touched = fs.statted();
    assert!(
        touched
            .iter()
            .all(|path| !path.starts_with(r"E:\") && !path.starts_with(r"\\")),
        "the removable drive and the share were never asked: {touched:?}"
    );
    // The key is the target's: it changes when the target is saved again.
    let key = |entry: &Entry| {
        MediaKey::at(PathBuf::from(r"C:\art1660\poster.png"), entry, Some(192)).expect("a key")
    };
    let saved = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    let before = picture("poster.png", 0);
    let after = Entry::new("poster.png", EntryKind::File, 5, Some(saved), 0);
    assert_ne!(key(&before), key(&after));
}

/// A symbolic link to a file shows its target's icon, whatever the link is called, with the
/// shortcut arrow (#1854). A target that is gone or on a share is known by its name, and the share
/// is never asked.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_link_to_a_file_shows_its_targets_icon(cx: &mut TestAppContext) {
    let dir = r"C:\links1854";
    let fs = FakeFs::new();
    let links = [
        ("chain", r"C:\links1854\program"),
        ("gone", r"C:\real1854\gone.mp4"),
        ("loop", r"C:\links1854\loop"),
        ("notes", r"C:\real1854\notes.txt"),
        ("program", r"C:\real1854\app.exe"),
        ("share", r"\\nas\share\song.mp3"),
        ("wrong.txt", r"C:\real1854\app.exe"),
    ];
    let link = |name: &str| Entry::new(name, EntryKind::Link { is_dir: false }, 0, None, 0x400);
    fs.insert_dir(dir, links.iter().map(|(name, _)| link(name)).collect());
    for (name, target) in links {
        fs.insert_link(Path::new(dir).join(name), target);
    }
    fs.insert_dir(
        r"C:\real1854",
        vec![file("app.exe", 100), file("notes.txt", 100)],
    );
    fs.insert_dir(r"\\nas\share", vec![file("song.mp3", 100)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    let expected = [
        ("chain", "icon: own"),
        ("gone", "icon: as gone.mp4"),
        ("loop", "icon: as loop"),
        ("notes", "icon: as notes.txt"),
        ("program", "icon: own"),
        ("share", "icon: as song.mp3"),
        ("wrong.txt", "icon: own"),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        crate::explorer::drawn::take();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let drawn = crate::explorer::drawn::take();
        let wrong: Vec<_> = expected
            .iter()
            .filter(|(name, icon)| {
                !drawn.iter().any(|(item, marks)| {
                    item == name && marks.contains(*icon) && marks.contains("link arrow")
                })
            })
            .collect();
        if wrong.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "{wrong:?} not in {drawn:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    let app = (PathBuf::from(r"C:\real1854\app.exe"), MediaKind::SystemIcon);
    assert_eq!(loaded_media(&view, cx), [app], "one icon for all three");
    let touched = fs.statted();
    assert!(
        touched.iter().all(|path| !path.starts_with(r"\\")),
        "the share was asked: {touched:?}"
    );
}

/// Grid view: videos get a frame from the shell (asked off the UI thread), shown like a photo. A
/// video without one keeps its type icon and isn't asked again when it scrolls back into view.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn grid_view_shows_video_frames(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\clips",
        vec![
            file("broken.mp4", 100),
            file("holiday.mkv", 100),
            file("notes.txt", 100),
            file("trip.mp4", 100),
            file("unavailable.mp4", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\clips");
    wait_until(cx, &view, "load", loaded(r"C:\clips"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\clips\holiday.mkv"), MediaKind::Video),
        (PathBuf::from(r"C:\clips\trip.mp4"), MediaKind::Video),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected
        || !shell
            .video_thumbs
            .lock()
            .contains(&PathBuf::from(r"C:\clips\broken.mp4"))
    {
        assert!(
            Instant::now() < deadline,
            "video frames not loaded: {:?}",
            loaded_media(&view, cx)
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shell
        .video_thumbs
        .lock()
        .contains(&PathBuf::from(r"C:\clips\unavailable.mp4"))
    {
        assert!(Instant::now() < deadline, "unavailable.mp4 never asked");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.video_thumbs.lock().clone();
    asked.sort();
    asked.dedup();
    assert_eq!(
        asked,
        [
            PathBuf::from(r"C:\clips\broken.mp4"),
            PathBuf::from(r"C:\clips\holiday.mkv"),
            PathBuf::from(r"C:\clips\trip.mp4"),
            PathBuf::from(r"C:\clips\unavailable.mp4"),
        ],
        "only videos"
    );
    // Back to details and to the grid again: nothing is asked for twice.
    cx.simulate_keystrokes("ctrl-shift-6");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-2");
    for _ in 0..20 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = shell.video_thumbs.lock().clone();
    let times = |name: &str| asked.iter().filter(|p| p.ends_with(name)).count();
    assert_eq!(
        times("broken.mp4"),
        1,
        "a video without a thumbnail isn't asked twice"
    );
    assert_eq!(times("trip.mp4"), 1, "a loaded one comes from the cache");
    assert!(
        times("unavailable.mp4") >= 2,
        "asked again when the host couldn't be reached: {asked:?}"
    );
}

/// A thumbnail whose decoded image was freed comes back in the next frame from its compressed
/// copy, without reading the file again (here the file can't be read at all).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn freed_thumbnails_come_back_from_the_compressed_copy_at_once(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100), file("b.png", 100)]);
    fs.set_content(r"C:\pics\a.png", png_bytes(400, 200));
    fs.set_content(r"C:\pics\b.png", png_bytes(50, 50));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\pics");
    wait_until(cx, &view, "load", loaded(r"C:\pics"));
    cx.simulate_keystrokes("ctrl-shift-2");
    let both = vec![
        (PathBuf::from(r"C:\pics\a.png"), MediaKind::Thumbnail),
        (PathBuf::from(r"C:\pics\b.png"), MediaKind::Thumbnail),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != both {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    fs.hang(r"C:\pics\a.png");
    fs.hang(r"C:\pics\b.png");
    view.update(cx, |v, cx| v.media.update(cx, |m, cx| m.drop_decoded(cx)));
    assert!(loaded_media(&view, cx).is_empty());
    let loads = crate::media::THUMBNAIL_LOADS.load(std::sync::atomic::Ordering::Relaxed);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(loaded_media(&view, cx), both);
    assert_eq!(
        crate::media::THUMBNAIL_LOADS.load(std::sync::atomic::Ordering::Relaxed),
        loads,
        "decoded in the frame, not handed to the loader"
    );
    fs.release_all();
}

/// A `w`×`h` JPEG, as design files embed their thumbnails.
fn jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([30, 120, 200]));
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut out)
        .encode_image(&img)
        .unwrap();
    out
}

/// A Photoshop file whose image resources hold `jpeg` as its thumbnail (resource 1036).
fn psd_with_thumbnail(jpeg: &[u8]) -> Vec<u8> {
    let mut thumb = Vec::new();
    for v in [
        1u32,
        160,
        90,
        480,
        43200,
        u32::try_from(jpeg.len()).unwrap(),
    ] {
        thumb.extend_from_slice(&v.to_be_bytes());
    }
    thumb.extend_from_slice(&24u16.to_be_bytes());
    thumb.extend_from_slice(&1u16.to_be_bytes());
    thumb.extend_from_slice(jpeg);
    let mut resource = b"8BIM".to_vec();
    resource.extend_from_slice(&1036u16.to_be_bytes());
    // An empty name, padded to two bytes.
    resource.extend_from_slice(&[0, 0]);
    resource.extend_from_slice(&u32::try_from(thumb.len()).unwrap().to_be_bytes());
    let odd = thumb.len() % 2 == 1;
    resource.extend(thumb);
    if odd {
        resource.push(0);
    }
    let mut out = b"8BPS".to_vec();
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&900u32.to_be_bytes());
    out.extend_from_slice(&1600u32.to_be_bytes());
    out.extend_from_slice(&8u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    // No color mode data.
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&u32::try_from(resource.len()).unwrap().to_be_bytes());
    out.extend(resource);
    // The layers and the image data would follow.
    out.extend_from_slice(&[0; 32]);
    out
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Design files show the thumbnail they carry (#365), read by Arke itself: Photoshop's from its
/// image resources, Illustrator's from its XMP. One without a thumbnail falls back to its type's
/// icon from then on. Windows is never asked for their thumbnails.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn design_files_show_the_thumbnail_they_carry(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\art365",
        vec![
            file("logo.ai", 100),
            file("plain.ai", 100),
            file("poster.psd", 100),
        ],
    );
    let jpeg = jpeg_bytes(160, 90);
    fs.set_content(r"C:\art365\poster.psd", psd_with_thumbnail(&jpeg));
    let xmp = format!(
        "%PDF-1.6\n<x:xmpmeta><xmpGImg:format>JPEG</xmpGImg:format><xmpGImg:image>{}</xmpGImg:image></x:xmpmeta>",
        base64(&jpeg)
    );
    fs.set_content(r"C:\art365\logo.ai", xmp.into_bytes());
    fs.set_content(r"C:\art365\plain.ai", b"%PDF-1.6\nno metadata".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\art365");
    wait_until(cx, &view, "load", loaded(r"C:\art365"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\art365\logo.ai"), MediaKind::Thumbnail),
        (PathBuf::from(r"C:\art365\poster.psd"), MediaKind::Thumbnail),
    ];
    let px = view.update(cx, |v, _| v.thumbnail_px());
    let plain_key = || {
        MediaKey::sized(Path::new(r"C:\art365"), &file("plain.ai", 100), Some(px))
            .map(|key| key.path)
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    // Nothing is asked for the one without: Arke has an icon for the type.
    while loaded_media(&view, cx) != expected || plain_key().is_some() {
        assert!(
            Instant::now() < deadline,
            "{:?} {:?}",
            loaded_media(&view, cx),
            plain_key()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shell.video_thumbs.lock().is_empty(),
        "Windows' thumbnails aren't asked for"
    );
    assert!(
        shell.type_icons.lock().is_empty(),
        "nor its icon: Arke has one for the type"
    );
}

/// A design file with no thumbnail of its own asks the provider Windows has for its type, once
/// (#1567); one with its own never does, and a refusal leaves the type's icon and isn't asked again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn design_files_without_a_thumbnail_ask_their_provider(cx: &mut TestAppContext) {
    crate::type_facts::THUMBNAILS.start(|ext| matches!(ext, "psd" | "ai"), || {});
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\art1567",
        vec![
            file("broken.psd", 100),
            file("plain.ai", 100),
            file("poster.psd", 100),
        ],
    );
    fs.set_content(
        r"C:\art1567\poster.psd",
        psd_with_thumbnail(&jpeg_bytes(160, 90)),
    );
    fs.set_content(r"C:\art1567\plain.ai", b"%PDF-1.6\nno metadata".to_vec());
    fs.set_content(r"C:\art1567\broken.psd", b"8BPS no resources".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\art1567");
    wait_until(cx, &view, "load", loaded(r"C:\art1567"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![
        (PathBuf::from(r"C:\art1567\plain.ai"), MediaKind::Video),
        (
            PathBuf::from(r"C:\art1567\poster.psd"),
            MediaKind::Thumbnail,
        ),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected || shell.video_thumbs.lock().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "{:?} {:?}",
            loaded_media(&view, cx),
            shell.video_thumbs.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Drawn on again: nothing is asked twice.
    for _ in 0..20 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut asked = shell.video_thumbs.lock().clone();
    asked.sort();
    assert_eq!(
        asked,
        [
            PathBuf::from(r"C:\art1567\broken.psd"),
            PathBuf::from(r"C:\art1567\plain.ai"),
        ],
        "the file with its own thumbnail is never asked for, the others once"
    );
}

/// Songs get the cover art they hold, from the same host as video frames; one without keeps its
/// icon (#449). Neither wears the play mark videos get in the icons view (#481).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn songs_show_their_cover_and_videos_a_play_mark(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\music449",
        vec![
            file("broken.flac", 100),
            file("song.mp3", 100),
            file("trip.mp4", 100),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\music449");
    wait_until(cx, &view, "load", loaded(r"C:\music449"));

    cx.simulate_keystrokes("ctrl-shift-1");
    let expected = vec![
        (PathBuf::from(r"C:\music449\song.mp3"), MediaKind::Video),
        (PathBuf::from(r"C:\music449\trip.mp4"), MediaKind::Video),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected
        || !shell
            .video_thumbs
            .lock()
            .contains(&PathBuf::from(r"C:\music449\broken.flac"))
    {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let badge = cx
        .debug_bounds("video-badge")
        .expect("the video's play mark");
    let frame = cx
        .debug_bounds("name:trip.mp4")
        .expect("the video's name under its tile");
    assert!(
        badge.origin.x < frame.origin.x + frame.size.width && badge.origin.y < frame.origin.y,
        "the mark sits on the video's tile, above its name: {badge:?} {frame:?}"
    );
}

/// Folders customized in File Explorer show their own icon (#274), from the file their
/// `desktop.ini` names: at the list icon's size in Details, at the tile's in large icons (the
/// largest frame of an `.ico`). Only folders Windows reads a `desktop.ini` for (read-only or
/// system), and never the icons Windows gives its own folders. Nothing is written.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini and Windows paths")]
fn customized_folders_show_their_own_icon(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let folder =
        |name: &str, attributes: u32| Entry::new(name, EntryKind::Dir, 0, None, attributes);
    fs.insert_dir(
        r"C:\art274",
        vec![
            folder("Covers", 0x11),
            folder("Docs", 0x11),
            folder("Plain", 0x10),
            folder("Team", 0x14),
        ],
    );
    let utf16 = |text: &str| {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    };
    let cover = "[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n";
    fs.set_content(r"C:\art274\Covers\desktop.ini", utf16(cover));
    fs.set_content(r"C:\art274\Plain\desktop.ini", utf16(cover));
    fs.set_content(
        r"C:\art274\Docs\desktop.ini",
        utf16("[.ShellClassInfo]\r\nIconResource=%SystemRoot%\\system32\\imageres.dll,-112\r\n"),
    );
    fs.set_content(
        r"C:\art274\Team\desktop.ini",
        b"[.ShellClassInfo]\r\nIconFile=\"D:\\icons\\team.ico\"\r\nIconIndex=2\r\n".to_vec(),
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\art274");
    wait_until(cx, &view, "load", loaded(r"C:\art274"));

    let expected = vec![
        (PathBuf::from(r"C:\art274\Covers"), MediaKind::FolderIcon),
        (PathBuf::from(r"C:\art274\Team"), MediaKind::FolderIcon),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while loaded_media(&view, cx) != expected {
        assert!(Instant::now() < deadline, "{:?}", loaded_media(&view, cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = shell.resource_icons.lock().clone();
    let cover_ico = PathBuf::from(r"C:\art274\Covers\cover.ico");
    assert!(
        asked
            .iter()
            .any(|(file, index, px)| *file == cover_ico && *index == 0 && *px <= 64),
        "the list asks at its icon's size: {asked:?}"
    );
    assert!(
        asked
            .iter()
            .any(|(file, index, _)| file == Path::new(r"D:\icons\team.ico") && *index == 2),
        "{asked:?}"
    );
    assert!(
        asked
            .iter()
            .all(|(file, ..)| !file.starts_with(r"C:\art274\Plain")
                && !file.starts_with(r"C:\Windows")),
        "neither a plain folder's desktop.ini nor Windows' own folder icon: {asked:?}"
    );

    // Extra large icons: the icon at the size a plain folder's icon is drawn at (128), not at the
    // thumbnail's (192), so it takes the same box as the folders beside it (#1249).
    cx.simulate_keystrokes("ctrl-shift-1");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shell
        .resource_icons
        .lock()
        .iter()
        .any(|(file, _, px)| *file == cover_ico && *px >= 128)
    {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            shell.resource_icons.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    // At the window's scale: what a 128 px plain folder icon is extracted at.
    let icon_px = cx.update(|window, _| crate::media::icon_source_px(128., window.scale_factor()));
    assert!(
        shell
            .resource_icons
            .lock()
            .iter()
            .all(|(_, _, px)| *px <= icon_px),
        "never asked at the thumbnail size: {:?}",
        shell.resource_icons.lock()
    );
    // Read off the UI thread, as everything that reads the disk.
    let ini = std::thread::spawn(move || {
        arke_core::Fs::read(&*fs, Path::new(r"C:\art274\Covers\desktop.ini"), 1024).unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(ini, utf16(cover), "desktop.ini is left as it was");
}

/// The sidebar's tree shows a subfolder's own icon as the list does (#2481), reading only for the
/// rows on screen: a folder of the tree can have hundreds.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini and Windows paths")]
fn the_tree_shows_folders_own_icons_for_the_rows_on_screen(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let names: Vec<String> = (0..200).map(|i| format!("f{i:03}")).collect();
    fs.insert_dir(r"C:\art2481", vec![dir("b")]);
    fs.insert_dir(
        r"C:\art2481\b",
        names
            .iter()
            .map(|name| Entry::new(name.as_str(), EntryKind::Dir, 0, None, 0x11))
            .collect(),
    );
    for name in &names {
        fs.set_content(
            format!(r"C:\art2481\b\{name}\desktop.ini"),
            b"[.ShellClassInfo]\r\nIconResource=cover.ico,0\r\n".to_vec(),
        );
    }
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\art2481");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\art2481"));
    wait_until(cx, &view, "sidebar", |v| !v.places.is_empty());
    let b = PathBuf::from(r"C:\art2481\b");
    let pin = b.clone();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(move |st| st.pinned = vec![pin], cx));
    });
    let chevron: &'static str = format!("fchev-0-{}", b.display()).leak();
    draw_until(cx, "the pinned folder's arrow", |cx| {
        cx.debug_bounds(chevron).is_some()
    });
    click_drawn(cx, chevron);
    draw_until(cx, "the first subfolder's own icon", |cx| {
        cx.debug_bounds("folder-icon own f000").is_some()
    });
    draw_frames(cx, 20);
    let asked = shell.resource_icons.lock().clone();
    let last = PathBuf::from(r"C:\art2481\b\f199\cover.ico");
    assert!(
        asked.iter().all(|(file, ..)| *file != last),
        "a row out of view reads nothing"
    );
}

/// A folder given its icon while Arke runs shows it once the shell says icons changed, or on F5
/// (#2364): the folder keeps its date when its `desktop.ini` or the icon file is written over, so
/// an icon that wasn't there when first looked for was never looked for again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "desktop.ini and Windows paths")]
fn a_folder_s_icon_is_read_again_when_icons_change(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\art2364",
        vec![Entry::new("Covers", EntryKind::Dir, 0, None, 0x14)],
    );
    let names = |file: &str| {
        fs.set_content(
            r"C:\art2364\Covers\desktop.ini",
            format!("[.ShellClassInfo]\r\nIconResource={file},0\r\n").into_bytes(),
        );
    };
    let shell = Arc::new(FakeShell::default());
    let until =
        |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&VisualTestContext) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done(cx) {
                assert!(Instant::now() < deadline, "{what}");
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
        };
    let asked = |file: &str| {
        let file = Path::new(r"C:\art2364\Covers").join(file);
        shell.resource_icons.lock().iter().any(|(f, ..)| *f == file)
    };
    // The fake shell reads an icon from `.ico` files only: this one can't be read.
    names("half-written.tmp");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\art2364");
    wait_until(cx, &view, "load", loaded(r"C:\art2364"));
    until(cx, "the first look", &|_| asked("half-written.tmp"));
    cx.run_until_parked();

    names("cover.ico");
    cx.update(|_, cx| crate::media::MediaStore::reread_icons(cx));
    let covers = (PathBuf::from(r"C:\art2364\Covers"), MediaKind::FolderIcon);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !loaded_media(&view, cx).contains(&covers) {
        assert!(Instant::now() < deadline, "the icon after the notice");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    names("other.ico");
    cx.simulate_keystrokes("f5");
    until(cx, "the icon named since, on F5", &|_| asked("other.ico"));
    let asks = shell.resource_icons.lock().len();
    for _ in 0..10 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        shell.resource_icons.lock().len(),
        asks,
        "read once each time"
    );
}

/// An Internet shortcut shows the icon its `[InternetShortcut]` section names (#1286): `IconFile`
/// and `IconIndex`, a relative file taken from the shortcut's folder, in UTF-8 or UTF-16 files.
/// One that names none, or none that can be read, is not asked about anything it doesn't name.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn internet_shortcuts_show_the_icon_they_name(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\url1286",
        vec![
            file("Steam.url", 100),
            file("Relative.url", 100),
            file("Plain.url", 100),
        ],
    );
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(
        "[InternetShortcut]\r\nURL=steam://rungameid/730\r\nIconFile=D:\\steam\\games\\abc.ico\r\nIconIndex=1\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    fs.set_content(r"C:\url1286\Steam.url", utf16);
    fs.set_content(
        r"C:\url1286\Relative.url",
        b"[InternetShortcut]\r\nURL=https://a.example/\r\nICONFILE=icons\\rel.ico\r\n".to_vec(),
    );
    fs.set_content(
        r"C:\url1286\Plain.url",
        b"[InternetShortcut]\r\nURL=https://a.example/\r\n".to_vec(),
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\url1286");
    wait_until(cx, &view, "load", loaded(r"C:\url1286"));

    let wanted = [
        (PathBuf::from(r"D:\steam\games\abc.ico"), 1),
        (PathBuf::from(r"C:\url1286\icons\rel.ico"), 0),
    ];
    let deadline = Instant::now() + Duration::from_secs(20);
    while !wanted.iter().all(|(file, index)| {
        shell
            .resource_icons
            .lock()
            .iter()
            .any(|(f, i, _)| f == file && i == index)
    }) {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            shell.resource_icons.lock()
        );
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shell
            .resource_icons
            .lock()
            .iter()
            .all(|(f, ..)| wanted.iter().any(|(file, _)| f == file)),
        "a shortcut without an icon asks for none: {:?}",
        shell.resource_icons.lock()
    );
}

/// With "Thumbnails on network locations" off, network locations get no thumbnails and no system
/// icons (local disks only); on, they get thumbnails and programs' icons (#2892), and no icon is
/// read for a shortcut, which may point anywhere.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn network_folders_get_no_thumbnails_or_system_icons(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"\\server\share",
        vec![
            file("a.png", 100),
            file("app.exe", 100),
            file("go.lnk", 100),
        ],
    );
    fs.set_content(r"\\server\share\a.png", png_bytes(10, 10));
    fs.insert_dir(r"C:\w", Vec::new());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\w");
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    set_network_thumbnails(cx, false);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"\\server\share"), NavKind::New, cx);
    });
    wait_until(cx, &view, "share", loaded(r"\\server\share"));
    cx.simulate_keystrokes("ctrl-shift-2");
    for _ in 0..20 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(loaded_media(&view, cx).is_empty());
    assert!(shell.icons.lock().is_empty());

    network_thumbnails_on(cx);
    draw_with_clock(cx, "a thumbnail after enabling the setting", |cx| {
        thumbnails_made(&view, cx) == 1 && !shell.icons.lock().is_empty()
    });
    draw_frames(cx, 30);
    assert_eq!(
        *shell.icons.lock(),
        [PathBuf::from(r"\\server\share\app.exe")],
        "the program's, and not the shortcut's"
    );
}

/// Sets "Thumbnails on network locations" (the tests below ask for it explicitly: they are about
/// how it works, not about its default).
fn set_network_thumbnails(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.network_thumbnails = on, cx));
    });
}

fn network_thumbnails_on(cx: &mut VisualTestContext) {
    set_network_thumbnails(cx, true);
}

/// The thumbnails of pictures made so far.
fn thumbnails_made(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> usize {
    loaded_media(view, cx)
        .iter()
        .filter(|(_, kind)| *kind == MediaKind::Thumbnail)
        .count()
}

/// Draws frames, moving the clock on (the network lane looks again after short waits), until `done`.
fn draw_with_clock(
    cx: &mut VisualTestContext,
    what: &str,
    done: impl Fn(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        cx.executor().advance_clock(Duration::from_millis(50));
        draw_frames(cx, 1);
    }
}

/// A share is read one picture at a time, and a server that stops answering holds that one read
/// and no more: the other reads (and every local one) go on, instead of the three threads that read
/// pictures all being stuck on it (#1606). Once it answers, the pictures come one after another.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_share_is_read_one_picture_at_a_time(cx: &mut TestAppContext) {
    let dir = r"\\nas1606\pics";
    let bytes = png_bytes(40, 30);
    let names = ["a.png", "b.png", "c.png", "d.png", "e.png"];
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        names
            .iter()
            .map(|name| file(name, bytes.len() as u64))
            .collect(),
    );
    for name in names {
        let path = Path::new(dir).join(name);
        fs.set_content(&path, bytes.clone());
        // The server doesn't answer.
        fs.hang(&path);
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    network_thumbnails_on(cx);
    cx.simulate_keystrokes("ctrl-shift-2");
    draw_with_clock(cx, "a read under way", |_| !fs.read_paths().is_empty());
    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(50));
        draw_frames(cx, 1);
    }
    assert_eq!(
        fs.most_reads_at_once(),
        1,
        "one read of the server, hung: {:?}",
        fs.read_paths()
    );

    fs.release_all();
    draw_with_clock(cx, "every picture", |cx| thumbnails_made(&view, cx) == 5);
    assert_eq!(fs.most_reads_at_once(), 1, "one at a time all along");
}

/// Over the network a file of any size gets its thumbnail (#2147): a big picture is read (in
/// pieces it lets go of once it scrolls away), and a big presentation or video is asked of
/// Windows, whose providers read what they need of it. No size keeps a file to its icon.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn big_files_get_thumbnails_over_the_network(cx: &mut TestAppContext) {
    let dir = r"\\nas2147\pics";
    let bytes = png_bytes(40, 30);
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![
            file("big.png", 40 << 20),
            file("deck.pptx", 80 << 20),
            file("long.mp4", 900 << 20),
            file("small.png", bytes.len() as u64),
        ],
    );
    for name in ["big.png", "small.png"] {
        fs.set_content(Path::new(dir).join(name), bytes.clone());
    }
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    network_thumbnails_on(cx);
    cx.simulate_keystrokes("ctrl-shift-2");
    draw_with_clock(cx, "both pictures, the presentation and the video", |cx| {
        thumbnails_made(&view, cx) == 2 && shell.video_thumbs.lock().len() == 2
    });
    let mut asked = shell.video_thumbs.lock().clone();
    asked.sort();
    assert_eq!(
        asked,
        [
            Path::new(dir).join("deck.pptx"),
            Path::new(dir).join("long.mp4")
        ]
    );
    assert_eq!(
        fs.most_reads_at_once(),
        1,
        "still one read of the server at a time"
    );
}

/// A thumbnail already in the cache reads nothing over the line, so it doesn't wait for the
/// server's turn: it shows while another picture there is still being read (#2147).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn a_cached_thumbnail_on_a_share_does_not_wait_for_its_turn(cx: &mut TestAppContext) {
    let dir = r"\\nas2147b\pics";
    let bytes = png_bytes(40, 30);
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![
            file("a.png", bytes.len() as u64),
            file("b.png", bytes.len() as u64),
        ],
    );
    for name in ["a.png", "b.png"] {
        fs.set_content(Path::new(dir).join(name), bytes.clone());
    }
    // The server doesn't answer for the first picture.
    fs.hang(Path::new(dir).join("a.png"));
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    network_thumbnails_on(cx);
    cx.simulate_keystrokes("ctrl-shift-2");
    // The second one's thumbnail was made before.
    let px = view.update(cx, |v, _| v.thumbnail_px());
    let key = arke_core::thumb_cache::ThumbKey {
        path: Path::new(dir).join("b.png"),
        modified: None,
        size: bytes.len() as u64,
        px,
    };
    crate::media::thumb_cache().load(&key, || {
        Some(arke_core::thumbs::Thumbnail {
            width: 4,
            height: 3,
            rgba: vec![255; 48],
        })
    });
    // Either may be first: the kept one waits for nothing.
    draw_with_clock(cx, "the kept thumbnail while the first read hangs", |cx| {
        thumbnails_made(&view, cx) == 1 && !fs.read_paths().is_empty()
    });
    assert_eq!(
        fs.read_paths(),
        [Path::new(dir).join("a.png")],
        "the kept one isn't read"
    );
    fs.release_all();
    draw_with_clock(cx, "the first picture once the server answers", |cx| {
        thumbnails_made(&view, cx) == 2
    });
}

/// Nothing is read from a server while Arke copies from or to it: the copy has the line. The
/// pictures come once it is done (#1606).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn thumbnails_over_the_network_wait_for_a_copy_there(cx: &mut TestAppContext) {
    let dir = r"\\nas1606c\pics";
    let bytes = png_bytes(40, 30);
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![
            file("a.png", bytes.len() as u64),
            file("b.png", bytes.len() as u64),
        ],
    );
    for name in ["a.png", "b.png"] {
        fs.set_content(Path::new(dir).join(name), bytes.clone());
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    // A copy of a file from the server is running.
    let progress = crate::shell::OpProgress::default();
    let claim = crate::op_queue::Claim::new(
        Vec::new(),
        [Path::new(dir).join("a.png").as_path()],
        crate::op_queue::Load::Heavy,
    );
    let copy = crate::op_queue::enter(claim, false, &progress, || false).expect("starts at once");
    network_thumbnails_on(cx);
    cx.simulate_keystrokes("ctrl-shift-2");
    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(50));
        draw_frames(cx, 1);
    }
    assert!(
        fs.read_paths().is_empty(),
        "read while a copy runs: {:?}",
        fs.read_paths()
    );
    drop(copy);
    draw_with_clock(cx, "the pictures after the copy", |cx| {
        thumbnails_made(&view, cx) == 2
    });
}

/// Draws `count` frames, giving background work time to deliver.
fn draw_frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Folders whose listing was read for the pictures on their icon, under `prefix`, sorted.
fn picture_reads(prefix: &str) -> Vec<PathBuf> {
    let mut reads: Vec<PathBuf> = crate::media::FOLDER_PICTURE_READS
        .lock()
        .iter()
        .filter(|path| path.starts_with(prefix))
        .cloned()
        .collect();
    reads.sort();
    reads
}

/// Draws frames until `done` (which may read through the context) holds.
fn draw_until(
    cx: &mut VisualTestContext,
    what: &str,
    done: impl Fn(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        draw_frames(cx, 1);
    }
}

fn picture_folder(name: &str, secs: u64) -> Entry {
    let modified = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    Entry::new(name, EntryKind::Dir, 0, Some(modified), 0x10)
}

/// A folder that holds pictures shows the first of them on its icon in the icons view (#324),
/// tucked into the folder: a `folder.*` or `cover.*` first, then the pictures by name, two at
/// most. Each folder's listing is read once; one with none shows the type of a file in it, one
/// with nothing in it is drawn empty (#2185), and one with only folders keeps its plain icon; a
/// folder with an icon of its own and an online-only cloud folder aren't read at all.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folders_show_the_pictures_they_hold(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let plain = |name: &str, attributes: u32| Entry::new(name, EntryKind::Dir, 0, None, attributes);
    fs.insert_dir(
        r"C:\album324",
        vec![
            plain("Cloud", 0x40_0010),
            plain("Custom", 0x11),
            plain("Empty", 0x10),
            plain("Folders", 0x10),
            plain("Text", 0x10),
            plain("Trip", 0x10),
            plain("Tune", 0x10),
        ],
    );
    let hidden_cover = Entry::new("Folder.png", EntryKind::File, 100, None, 0x2);
    fs.insert_dir(
        r"C:\album324\Trip",
        vec![
            file("a.png", 100),
            file("m.png", 100),
            file("z.png", 100),
            file("notes.txt", 10),
        ],
    );
    fs.insert_dir(
        r"C:\album324\Tune",
        vec![file("a.png", 100), file("b.png", 100), hidden_cover],
    );
    fs.insert_dir(r"C:\album324\Empty", Vec::new());
    fs.insert_dir(r"C:\album324\Folders", vec![dir("more")]);
    fs.insert_dir(r"C:\album324\Text", vec![file("x.txt", 10)]);
    fs.insert_dir(r"C:\album324\Cloud", vec![file("a.png", 100)]);
    fs.insert_dir(r"C:\album324\Custom", vec![file("a.png", 100)]);
    for pic in [
        r"C:\album324\Trip\a.png",
        r"C:\album324\Trip\m.png",
        r"C:\album324\Trip\z.png",
        r"C:\album324\Tune\a.png",
        r"C:\album324\Tune\b.png",
        r"C:\album324\Tune\Folder.png",
    ] {
        fs.set_content(pic, png_bytes(60, 40));
    }
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\album324");
    wait_until(cx, &view, "load", loaded(r"C:\album324"));

    cx.simulate_keystrokes("ctrl-shift-2");
    let expected: Vec<(PathBuf, MediaKind)> = ["Empty", "Text", "Trip", "Tune"]
        .iter()
        .map(|name| {
            let path = Path::new(r"C:\album324").join(name);
            (path, MediaKind::FolderPictures)
        })
        .collect();
    draw_until(cx, "the folders' pictures", |cx| {
        view.update(cx, |v, cx| v.media.read(cx).loaded()) == expected
    });
    draw_frames(cx, 20);
    assert_eq!(
        picture_reads("C:\\album324"),
        [
            PathBuf::from(r"C:\album324\Empty"),
            PathBuf::from(r"C:\album324\Folders"),
            PathBuf::from(r"C:\album324\Text"),
            PathBuf::from(r"C:\album324\Trip"),
            PathBuf::from(r"C:\album324\Tune"),
        ],
        "each plain folder once; never the cloud folder or the one with its own icon"
    );
    assert!(
        cx.debug_bounds("folder-pictures").is_some(),
        "drawn on the folder's icon"
    );

    // Which pictures: the first two by name, and a hidden `Folder.png` before them.
    let px = view.update(cx, |v, _| v.thumbnail_px());
    let cached = |path: &str| {
        let key = arke_core::thumb_cache::ThumbKey {
            path: PathBuf::from(path),
            modified: None,
            size: 100,
            px,
        };
        crate::media::thumb_cache().in_memory(&key).is_some()
    };
    assert!(cached(r"C:\album324\Trip\a.png") && cached(r"C:\album324\Trip\m.png"));
    assert!(!cached(r"C:\album324\Trip\z.png"), "only two are made");
    assert!(cached(r"C:\album324\Tune\Folder.png") && cached(r"C:\album324\Tune\a.png"));
    assert!(!cached(r"C:\album324\Tune\b.png"));
}

/// #1001: a folder of videos shows their frames on its icon, made by Windows like the grid's; a
/// video Windows has no frame for is passed over for the next one.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folders_of_videos_show_their_frames(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\videos1001", vec![picture_folder("Clips", 1)]);
    fs.insert_dir(
        r"C:\videos1001\Clips",
        vec![
            file("alpha.mkv", 100),
            file("broken.mp4", 100),
            file("clip.mov", 100),
            file("notes.txt", 10),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\videos1001");
    wait_until(cx, &view, "load", loaded(r"C:\videos1001"));
    cx.simulate_keystrokes("ctrl-shift-2");
    let expected = vec![(
        PathBuf::from(r"C:\videos1001\Clips"),
        MediaKind::FolderPictures,
    )];
    draw_until(cx, "the folder's frames", |cx| {
        view.update(cx, |v, cx| v.media.read(cx).loaded()) == expected
    });
    let asked = shell.video_thumbs.lock().clone();
    assert_eq!(
        asked,
        [
            PathBuf::from(r"C:\videos1001\Clips\alpha.mkv"),
            PathBuf::from(r"C:\videos1001\Clips\broken.mp4"),
            PathBuf::from(r"C:\videos1001\Clips\clip.mov"),
        ],
        "by name, until two frames are made"
    );
    assert!(cx.debug_bounds("folder-pictures").is_some());
}

/// Nothing is read for a folder's icon with "Show thumbnails" off, nor below medium icons.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folder_pictures_follow_the_thumbnail_setting_and_the_icon_size(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\gate324", vec![picture_folder("Trip", 1)]);
    fs.insert_dir(r"C:\gate324\Trip", vec![file("a.png", 100)]);
    fs.set_content(r"C:\gate324\Trip\a.png", png_bytes(30, 30));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\gate324");
    wait_until(cx, &view, "load", loaded(r"C:\gate324"));
    let thumbnails = |cx: &mut VisualTestContext, on: bool| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx)
                .update(cx, |s, cx| s.update(|st| st.show_thumbnails = on, cx));
        });
    };

    thumbnails(cx, false);
    cx.simulate_keystrokes("ctrl-shift-2");
    draw_frames(cx, 30);
    assert!(
        picture_reads("C:\\gate324").is_empty(),
        "thumbnails are off"
    );

    // Small icons first, then thumbnails on: a frame drawn at large icons with them on would read.
    cx.simulate_keystrokes("ctrl-shift-4");
    draw_frames(cx, 5);
    thumbnails(cx, true);
    draw_frames(cx, 30);
    assert!(picture_reads("C:\\gate324").is_empty(), "small icons");

    cx.simulate_keystrokes("ctrl-shift-3");
    draw_until(cx, "medium icons read the folder", |_| {
        !picture_reads("C:\\gate324").is_empty()
    });
}

/// A network drive keeps its plain folder icons even with thumbnails on network locations
/// turned on: listing every subfolder there is not what that setting asks for.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn network_folders_are_not_read_for_pictures(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"D:\net324",
        vec![picture_folder("Trip", 1), file("p.png", 100)],
    );
    fs.insert_dir(r"D:\net324\Trip", vec![file("a.png", 100)]);
    fs.set_content(r"D:\net324\p.png", png_bytes(30, 30));
    fs.set_content(r"D:\net324\Trip\a.png", png_bytes(30, 30));
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"D:\net324");
    wait_until(cx, &view, "load", loaded(r"D:\net324"));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.network_thumbnails = true, cx));
    });
    cx.simulate_keystrokes("ctrl-shift-2");
    // The picture next to the folder is thumbnailed (so the setting works here) ...
    draw_until(cx, "the network thumbnail", |cx| {
        view.update(cx, |v, cx| v.media.read(cx).loaded())
            .contains(&(PathBuf::from(r"D:\net324\p.png"), MediaKind::Thumbnail))
    });
    draw_frames(cx, 30);
    // ... and the folder is never read.
    assert!(picture_reads("D:\\net324").is_empty());
    assert!(
        cx.debug_bounds("folder-pictures").is_none(),
        "the plain folder icon"
    );
}

/// Only the folders on screen (and a page around) are read, a few at a time: a folder of hundreds
/// of subfolders isn't read all at once, and scrolling on drops the ones not started.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn only_visible_folders_are_read_and_scrolling_cancels_the_rest(cx: &mut TestAppContext) {
    // The screens at either end with a page around them are some 430 folders: a machine too slow
    // to scroll on before the first ones are read reads them all.
    const COUNT: usize = 1000;
    let fs = FakeFs::new();
    let folders: Vec<Entry> = (0..COUNT)
        .map(|i| picture_folder(&format!("f{i:03}"), 1))
        .collect();
    fs.insert_dir(r"C:\many324", folders);
    for i in 0..COUNT {
        let dir = format!(r"C:\many324\f{i:03}");
        fs.insert_dir(&dir, vec![file("a.png", 100)]);
        fs.set_content(format!(r"{dir}\a.png"), png_bytes(8, 8));
        // Slow enough that the queue is still full when the view scrolls on.
        fs.set_delay(&dir, Duration::from_millis(20));
    }
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\many324");
    wait_until(cx, &view, "load", loaded(r"C:\many324"));

    cx.simulate_keystrokes("ctrl-shift-2");
    draw_until(cx, "the first read", |_| {
        !picture_reads("C:\\many324").is_empty()
    });
    cx.simulate_keystrokes("end");
    let last = PathBuf::from(format!(r"C:\many324\f{:03}", COUNT - 1));
    draw_until(cx, "the last folder", |_| {
        picture_reads("C:\\many324").contains(&last)
    });
    draw_frames(cx, 20);
    let reads = picture_reads("C:\\many324");
    assert!(
        reads.len() < COUNT / 2,
        "{} of {COUNT} folders read",
        reads.len()
    );
    assert!(
        !reads.contains(&PathBuf::from(r"C:\many324\f300")),
        "a folder never on screen"
    );
}

/// A folder that changes (its modified time is part of what the picture is made for) is read
/// again, so a picture added to an empty folder shows on its icon.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_changed_folder_gets_its_picture(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\change324", vec![picture_folder("Trip", 1)]);
    fs.insert_dir(r"C:\change324\Trip", vec![dir("notes")]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, r"C:\change324");
    wait_until(cx, &view, "load", loaded(r"C:\change324"));
    cx.simulate_keystrokes("ctrl-shift-2");
    draw_until(cx, "the first read", |_| {
        picture_reads("C:\\change324").len() == 1
    });
    draw_frames(cx, 20);
    assert!(
        view.update(cx, |v, cx| v.media.read(cx).loaded())
            .is_empty(),
        "no picture yet"
    );

    fs.insert_dir(r"C:\change324\Trip", vec![file("a.png", 100)]);
    fs.set_content(r"C:\change324\Trip\a.png", png_bytes(30, 20));
    fs.add_entry(Path::new(r"C:\change324"), picture_folder("Trip", 2));
    fs.emit_changed(Path::new(r"C:\change324"), &["Trip"]);
    let expected = vec![(
        PathBuf::from(r"C:\change324\Trip"),
        MediaKind::FolderPictures,
    )];
    draw_until(cx, "the picture", |cx| {
        view.update(cx, |v, cx| v.media.read(cx).loaded()) == expected
    });
    assert_eq!(picture_reads("C:\\change324").len(), 2, "read again once");
}

/// #280: Arke's own type icons wear the icon of their default app in a corner, asked once per
/// type (never for a type Windows' icon stands for, which shows the app already), in the icons
/// view; on a list's small icons it would hide what the file is.
#[gpui::test]
fn type_icons_wear_their_apps_badge(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\notes280",
        vec![
            file("a.txt", 10),
            file("b.txt", 10),
            file("c.zip", 10),
            file("plan.dwg", 10),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    shell.app_icon_types.lock().push("txt".to_owned());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\notes280");
    wait_until(cx, &view, "load", loaded(r"C:\notes280"));
    draw_frames(cx, 3);
    assert!(shell.app_icons.lock().is_empty(), "no badges in the list");
    cx.simulate_keystrokes("ctrl-shift-2");
    let badge = (PathBuf::from("*.txt"), MediaKind::AppBadge);
    draw_until(cx, "the text files' badge", |cx| {
        loaded_media(&view, cx).contains(&badge)
    });
    draw_frames(cx, 2);
    assert!(
        cx.debug_bounds("app-badge").is_some(),
        "drawn on the text files' icons"
    );
    let mut asked = shell.app_icons.lock().clone();
    asked.sort();
    assert_eq!(asked, ["txt", "zip"], "once per type; not for the drawing");
}

/// On a disk that seeks, a photo's EXIF preview stands in for its bigger thumbnail and is drawn at
/// the thumbnail's size however small it is; once the photo is read its thumbnail takes the
/// preview's place and the preview goes. A preview made after its photo came isn't kept.
#[gpui::test]
fn a_photos_preview_stands_in_until_the_photo_is_read(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\hdd", vec![]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\hdd");
    wait_until(cx, &view, "load", loaded(r"C:\hdd"));
    let photo = MediaKey::sized(
        Path::new(r"C:\hdd"),
        &file("IMG_0001.JPG", 7_000_000),
        Some(384),
    )
    .expect("a thumbnail");
    let preview = photo.preview().expect("bigger than its preview");
    let picture = |width: u32, height: u32| arke_core::thumbs::Thumbnail {
        width,
        height,
        rgba: vec![200; width as usize * height as usize * 4],
    };
    let media = view.read_with(cx, |v, _| v.media.clone());
    media.update(cx, |m, cx| {
        assert!(m.get_or_nearby(&photo).is_none(), "nothing yet");
        m.deliver(preview.clone(), Some(picture(160, 120)), cx);
        let stand_in = m.get_or_nearby(&photo).expect("the preview stands in");
        assert_eq!(stand_in.size(0).width.0, 160, "at its own size");
        assert!(
            crate::media::is_preview(&stand_in),
            "drawn filling the tile"
        );

        m.deliver(photo.clone(), Some(picture(384, 288)), cx);
        let sharp = m.get_or_nearby(&photo).expect("the photo's thumbnail");
        assert_eq!(sharp.size(0).width.0, 384);
        assert!(!crate::media::is_preview(&sharp));
        assert!(m.get(&preview).is_none(), "the preview went");
        assert!(
            !crate::media::is_preview(&stand_in),
            "and is no preview anymore"
        );

        m.deliver(preview.clone(), Some(picture(160, 120)), cx);
        assert!(m.get(&preview).is_none(), "late: not kept");
    });
}
