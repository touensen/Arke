// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the details under a preview: the side pane's Info list and Quick Look's.

use super::*;
use crate::explorer::PreviewBody;
use gpui::{Bounds, Pixels, px};

/// A file with a long name, a type label longer than a narrow value column, a size and both
/// dates.
fn long_file() -> Entry {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    Entry::new(
        "quarterly-schema-migration-2026.backup-archive",
        EntryKind::File,
        1536,
        Some(at),
        0,
    )
    .with_created(Some(at))
}

fn previewed(v: &Explorer, cx: &App) -> bool {
    v.preview
        .read(cx)
        .shown()
        .is_some_and(|p| !matches!(p.body, PreviewBody::Loading(_)))
}

fn bounds(cx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"))
}

/// The preview pane's Info list as a screen reader reads it: each row's label and value, in
/// order. A row is read as one line, "Size: 12 B".
pub(super) fn info_rows(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    screen::connect(cx);
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| {
            n.role() == "Label"
                && n.json()["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("\"pane-info-row\""))
        })
        .filter_map(|n| {
            let (label, value) = n.value().split_once(": ")?;
            Some((label.to_owned(), value.to_owned()))
        })
        .collect()
}

/// The value of the Info list's row labelled `label`, as a screen reader reads it.
pub(super) fn info_value(cx: &mut VisualTestContext, label: &str) -> Option<String> {
    info_rows(cx)
        .into_iter()
        .find_map(|(l, value)| (l == label).then_some(value))
}

/// The labels of the Info list, in order.
fn labels(rows: &[(String, String)]) -> Vec<&str> {
    rows.iter().map(|(label, _)| label.as_str()).collect()
}

/// A file lists its type, size and both dates, and a narrow pane (its narrowest, 220 px) shows
/// all of each: the name takes a line of its own above the actions and wraps, and values wrap
/// instead of ending in "…".
#[gpui::test]
fn narrow_preview_pane_shows_every_detail_in_full(cx: &mut TestAppContext) {
    let entry = long_file();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![entry.clone()]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    cx.update(|_, cx| crate::prefs::set_preview_width(Some(px(220.)), cx));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.fit_for_test()), (true, 220.));

    let rows = info_rows(cx);
    assert_eq!(
        labels(&rows),
        [
            t!("col.type"),
            t!("col.size"),
            t!("col.created"),
            t!("col.modified"),
            t!("col.location"),
        ]
    );
    assert_eq!(rows[0].1, arke_core::format::type_label(&entry));
    assert_eq!(rows[1].1, arke_core::format::format_size(1536));
    assert_eq!(rows[2].1, "2026-01-01 00:00");
    assert_eq!(rows[4].1, r"C:\p");

    // The name is wider than the pane: it wraps over several lines, and the actions, which no
    // longer fit beside it, sit on the line below.
    let name = bounds(cx, "pane-name");
    assert!(
        name.size.height >= px(30.),
        "the name wraps instead of being cut: {name:?}"
    );
    let actions = bounds(cx, "pane-actions");
    assert!(
        actions.top() >= name.bottom(),
        "actions below the name: {actions:?} / {name:?}"
    );
    // A word of the type label is wider than the room beside the labels: each value goes under
    // its label.
    let label = bounds(cx, "pane-info-label-0");
    let kind = bounds(cx, "pane-info-value-0");
    assert!(kind.top() >= label.bottom(), "{kind:?} / {label:?}");
    assert!(kind.right() <= name.right() + px(1.), "inside the pane");
}

/// Width of `text` as the Info list draws it.
fn info_text_width(cx: &mut VisualTestContext, text: &str) -> Pixels {
    let run = gpui::TextRun {
        len: text.len(),
        font: crate::theme::ui_font_at(gpui::FontWeight::NORMAL),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let text = gpui::SharedString::from(text.to_owned());
    cx.update(|window, _| {
        window
            .text_system()
            .shape_line(text, crate::theme::fs_12(), &[run], None)
            .width
    })
}

/// In the narrowest pane, languages with long labels leave no value squeezed: each one is as wide
/// as its widest word, beside its label or under it. With room, they are beside again.
#[gpui::test]
fn long_labels_never_squeeze_a_value(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![long_file()]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    cx.update(|_, cx| crate::prefs::set_preview_width(Some(px(220.)), cx));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    for locale in ["de", "ru", "uk"] {
        rust_i18n::set_locale(locale);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let rows = info_rows(cx);
        assert_eq!(rows.len(), 5, "{locale}: {rows:?}");
        for (ix, (_, value)) in rows.iter().enumerate() {
            let id: &'static str = Box::leak(format!("pane-info-value-{ix}").into_boxed_str());
            let id_label: &'static str =
                Box::leak(format!("pane-info-label-{ix}").into_boxed_str());
            let drawn = bounds(cx, id);
            let label = bounds(cx, id_label);
            assert!(
                drawn.left() >= label.right() || drawn.top() >= label.bottom(),
                "{locale}: {drawn:?} over {label:?}"
            );
            for piece in value.split(|c: char| c.is_whitespace() || c == '\\') {
                let needed = info_text_width(cx, piece);
                assert!(
                    drawn.size.width + px(1.) >= needed,
                    "{locale}: {piece:?} needs {needed:?}, has {drawn:?}"
                );
            }
        }
    }

    rust_i18n::set_locale("en");
    cx.update(|_, cx| crate::prefs::set_preview_width(Some(px(420.)), cx));
    view.update(cx, |_, cx| cx.notify());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let label = bounds(cx, "pane-info-label-0");
    let kind = bounds(cx, "pane-info-value-0");
    assert!(kind.left() >= label.right(), "{kind:?} / {label:?}");
}

/// A short window: the preview gives up height so the name and every detail below it stay inside
/// the window (they were pushed off its bottom edge).
#[gpui::test]
fn a_short_window_keeps_the_details_on_screen(cx: &mut TestAppContext) {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    let entry = Entry::new(
        "meeting-notes-20260930.docx",
        EntryKind::File,
        49_152,
        Some(at),
        0,
    )
    .with_created(Some(at));
    let dir = r"C:\shares\team\progress\weekly\2026\applied-ai-project";
    let fs = FakeFs::new();
    fs.insert_dir(dir, vec![entry]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    let height = px(560.);
    cx.simulate_resize(gpui::size(px(1400.), height));
    cx.update(|_, cx| crate::prefs::set_preview_width(Some(px(360.)), cx));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    cx.run_until_parked();
    let rows = info_rows(cx);
    let last = rows.len() - 1;
    let id: &'static str = Box::leak(format!("pane-info-value-{last}").into_boxed_str());
    let location = bounds(cx, id);
    assert!(
        location.bottom() <= height,
        "the last detail ends inside the window: {location:?}"
    );
    let name = bounds(cx, "pane-name");
    assert!(name.top() >= px(0.) && name.bottom() <= height, "{name:?}");

    // With room again, the preview takes its full height back.
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    cx.run_until_parked();
    let tall = bounds(cx, "pane-name");
    assert!(
        tall.top() > name.top(),
        "the preview grew: {tall:?} / {name:?}"
    );
}

/// With room for a wide pane, the name and the actions share one line again.
#[gpui::test]
fn wide_preview_pane_keeps_the_name_beside_the_actions(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.txt", 5)]);
    fs.set_content(Path::new(r"C:\p\a.txt"), b"hello".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    cx.run_until_parked();
    let name = bounds(cx, "pane-name");
    let actions = bounds(cx, "pane-actions");
    assert!(
        actions.top() < name.bottom() && actions.left() > name.right(),
        "one line: {name:?} / {actions:?}"
    );
    // No creation time known (the fake listing has none): no empty row for it.
    let rows = info_rows(cx);
    assert!(!labels(&rows).contains(&t!("col.created").as_ref()));
}

/// A search hit that came without a creation time gets it from a stat off the UI thread (the
/// fake file system asserts that), so its Info list has the row too.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_hit_reads_its_creation_time(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\proj", vec![dir("docs")]);
    fs.insert_dir(r"C:\proj\docs", vec![file("report.txt", 5)]);
    fs.set_content(Path::new(r"C:\proj\docs\report.txt"), b"hello".to_vec());
    let (view, cx) = setup(
        cx,
        Arc::clone(&fs),
        Arc::new(FakeShell::default()),
        r"C:\proj",
    );
    wait_until(cx, &view, "load", loaded(r"C:\proj"));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.dispatch_action(FocusSearch);
    cx.simulate_input("report");
    wait_until(cx, &view, "search results", |v| final_hits(v).len() == 1);
    // Only the stat knows the creation time now; the hit keeps what the walk found.
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    fs.add_entry(
        Path::new(r"C:\proj\docs"),
        file("report.txt", 5).with_created(Some(at)),
    );
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "creation time read", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| p.entry.created == Some(at))
    });
    let rows = info_rows(cx);
    assert!(
        labels(&rows).contains(&t!("col.created").as_ref()),
        "{rows:?}"
    );
}

/// Quick Look keeps the whole card for the preview: no details list beside the stage; the title
/// bar's line under the name carries type, size and modified.
#[gpui::test]
fn quick_look_keeps_the_whole_card_for_the_preview(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![long_file()]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1600.), px(1000.)));
    cx.simulate_keystrokes("down space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    wait_until_app(cx, &view, "previewed", previewed);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-info").is_none(), "no details list");
    assert!(cx.debug_bounds("pane-info-value-0").is_none());
}

/// A video shows a frame in the preview pane, as in the icons view, without the frame's size as
/// its dimensions.
#[gpui::test]
fn a_video_previews_a_frame(cx: &mut TestAppContext) {
    let dir = r"C:\clips";
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![Entry::new("trip.mp4", EntryKind::File, 4096, None, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Image { .. })
    )));
    assert!(
        shell
            .video_thumbs
            .lock()
            .contains(&Path::new(dir).join("trip.mp4"))
    );
    let rows = info_rows(cx);
    // The size shown is the video's own, from its details, not the frame's (#574).
    let dimensions = t!("preview.dimensions").to_string();
    let shown: Vec<&str> = rows
        .iter()
        .filter(|(key, _)| *key == dimensions)
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(shown, ["1920 × 1080"], "{rows:?}");
}

/// Files of types Arke doesn't know (#1037, #365): the picture a program registered for the type
/// makes comes first, without a size it isn't the file's; else a text shows as text, and anything
/// that isn't one shows nothing, also when only its end isn't.
#[gpui::test]
fn types_arke_does_not_know_preview_what_they_hold(cx: &mut TestAppContext) {
    crate::type_facts::THUMBNAILS.start(|ext| ext == "cdr9", || {});
    let dir = r"C:\unknown";
    let words = "; keys\r\n".repeat(200);
    let mut turns = words.clone().into_bytes();
    turns.extend([1, 2, 3]);
    let contents = [
        ("a.cdr9", b"plain words, as it happens".to_vec()),
        ("b.ahk9", words.into_bytes()),
        ("c.sav9", vec![0x9c, 0x11, 0xf3, 0x07, 0x88]),
        ("d.sav9", turns),
        ("broken.cdr9", b"words again".to_vec()),
    ];
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        contents
            .iter()
            .map(|(name, content)| file(name, content.len() as u64))
            .collect(),
    );
    for (name, content) in contents {
        fs.set_content(Path::new(dir).join(name), content);
    }
    let (view, cx) = setup(cx, fs, Arc::default(), dir);
    wait_until(cx, &view, "load", loaded(dir));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    let dimensions = t!("preview.dimensions").to_string();
    for (name, shows) in [
        ("a.cdr9", "picture"),
        ("b.ahk9", "text"),
        ("broken.cdr9", "text"),
        ("c.sav9", "nothing"),
        ("d.sav9", "nothing"),
    ] {
        cx.simulate_keystrokes("down");
        wait_until_app(cx, &view, name, |v, cx| {
            previewed(v, cx)
                && v.preview
                    .read(cx)
                    .shown()
                    .is_some_and(|p| &*p.entry.name == name)
        });
        let body = view.update(cx, |v, cx| match &v.preview.read(cx).shown()?.body {
            PreviewBody::Image { .. } => Some("picture"),
            PreviewBody::Text { .. } => Some("text"),
            PreviewBody::Nothing => Some("nothing"),
            _ => None,
        });
        assert_eq!(body, Some(shows), "{name}");
        let rows = info_rows(cx);
        assert!(rows.iter().all(|(key, _)| *key != dimensions), "{rows:?}");
    }
}

/// A HEIC picture, which Arke can't decode, previews the picture Windows' provider for it makes
/// (#1392), and shows no dimensions (the picture's size isn't the file's).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_heic_picture_previews_what_windows_makes(cx: &mut TestAppContext) {
    let dir = r"C:\pics";
    let fs = FakeFs::new();
    fs.insert_dir(
        dir,
        vec![Entry::new("IMG_1.heic", EntryKind::File, 4096, None, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Image { .. })
    )));
    assert!(
        shell
            .video_thumbs
            .lock()
            .contains(&PathBuf::from(r"C:\pics\IMG_1.heic"))
    );
    let rows = info_rows(cx);
    let dimensions = t!("preview.dimensions").to_string();
    assert!(rows.iter().all(|(key, _)| *key != dimensions), "{rows:?}");
}

/// A JPEG XL picture previews what Windows makes of it, and shows the file's own size, which
/// Windows' picture doesn't have: it is read from the file's header (#1657, #1661). A file whose
/// header can't be read shows no picture, and no size that isn't its own.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_jpeg_xl_picture_previews_with_its_own_size(cx: &mut TestAppContext) {
    let dir = r"C:\pics1661";
    let fs = FakeFs::new();
    // A bare codestream: a height of 30 eights (240), the ratio 4:3 for the width.
    fs.set_content(format!(r"{dir}\good.jxl"), vec![0xFF, 0x0A, 0xFB, 0x02]);
    fs.set_content(format!(r"{dir}\torn.jxl"), vec![0xFF, 0x0A, 0xFB]);
    // One Windows makes no picture of, as on a PC without its extension for them.
    fs.set_content(
        format!(r"{dir}\broken-codec.jxl"),
        vec![0xFF, 0x0A, 0xFB, 0x02],
    );
    fs.insert_dir(
        dir,
        vec![
            Entry::new("broken-codec.jxl", EntryKind::File, 4, None, 0),
            Entry::new("good.jxl", EntryKind::File, 4, None, 0),
            Entry::new("torn.jxl", EntryKind::File, 3, None, 0),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "its size said without a picture", |v, cx| {
        v.preview.read(cx).media_shown().is_some()
    });
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Nothing)
    )));
    assert_eq!(
        info_value(cx, &t!("preview.dimensions")).as_deref(),
        Some("320 × 240")
    );
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", |v, cx| {
        previewed(v, cx)
            && v.preview
                .read(cx)
                .shown()
                .is_some_and(|p| p.path.ends_with("good.jxl"))
    });
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Image {
            width: 320,
            height: 240,
            ..
        })
    )));
    assert!(
        shell
            .video_thumbs
            .lock()
            .contains(&PathBuf::from(r"C:\pics1661\good.jxl"))
    );
    assert_eq!(
        info_value(cx, &t!("preview.dimensions")).as_deref(),
        Some("320 × 240")
    );

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the torn file previewed", |v, cx| {
        v.preview.read(cx).shown().is_some_and(|p| {
            p.path.ends_with("torn.jxl") && !matches!(p.body, PreviewBody::Loading(_))
        })
    });
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Nothing)
    )));
    assert_eq!(info_value(cx, &t!("preview.dimensions")), None);
}

/// A picture over the size Arke decodes (a PNG of 8192 × 4572 can be), or one it can't decode,
/// previews what Windows makes of it, as its thumbnail is, and shows the file's own size from its
/// header. A cloud placeholder is never opened for it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_picture_arke_cant_decode_previews_what_windows_makes(cx: &mut TestAppContext) {
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let dir = r"C:\pics2321";
    let over = arke_core::filetype::MAX_THUMBNAIL_SOURCE + 1;
    let fs = FakeFs::new();
    fs.set_content(
        format!(r"{dir}\a-over.png"),
        super::thumbnails::png_claiming(8192, 4572),
    );
    // Within the size limit, but its pixels are more than Arke decodes.
    fs.set_content(
        format!(r"{dir}\b-claims.png"),
        super::thumbnails::png_claiming(40_000, 40_000),
    );
    fs.set_content(
        format!(r"{dir}\c-cloud.png"),
        super::thumbnails::png_claiming(8192, 4572),
    );
    fs.insert_dir(
        dir,
        vec![
            Entry::new("a-over.png", EntryKind::File, over, None, 0),
            Entry::new("b-claims.png", EntryKind::File, 100, None, 0),
            Entry::new(
                "c-cloud.png",
                EntryKind::File,
                over,
                None,
                RECALL_ON_DATA_ACCESS,
            ),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), dir);
    wait_until(cx, &view, "load", loaded(dir));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    let shown = |name: &'static str| {
        move |v: &Explorer, cx: &App| {
            v.preview.read(cx).shown().is_some_and(|p| {
                p.path.ends_with(name) && !matches!(p.body, PreviewBody::Loading(_))
            })
        }
    };

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the oversized picture", shown("a-over.png"));
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Image {
            width: 8192,
            height: 4572,
            ..
        })
    )));
    assert_eq!(
        info_value(cx, &t!("preview.dimensions")).as_deref(),
        Some("8192 × 4572")
    );

    cx.simulate_keystrokes("down");
    wait_until_app(
        cx,
        &view,
        "the one claiming too much",
        shown("b-claims.png"),
    );
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Image {
            width: 40_000,
            height: 40_000,
            ..
        })
    )));

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the cloud file", shown("c-cloud.png"));
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Cloud)
    )));
    let asked = shell.video_thumbs.lock().clone();
    assert!(
        asked.contains(&PathBuf::from(format!(r"{dir}\a-over.png")))
            && asked.contains(&PathBuf::from(format!(r"{dir}\b-claims.png")))
            && !asked.contains(&PathBuf::from(format!(r"{dir}\c-cloud.png"))),
        "{asked:?}"
    );
}

/// Put a video into the loading state (past the grace period) and keep the real load from
/// replacing it.
fn video_loading(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    let preview = view.read_with(cx, |v, _| v.preview.clone());
    preview.update(cx, |p, cx| {
        let since = Instant::now()
            .checked_sub(Duration::from_secs(5))
            .expect("an instant in the past");
        p.show_loading_for_test(
            // Joined as the list joins it: on Linux `C:\clips` is a folder name of its own.
            Path::new(r"C:\clips").join("slow-trip.mp4"),
            Entry::new("slow-trip.mp4", EntryKind::File, 4096, None, 0),
            since,
            cx,
        );
    });
    cx.run_until_parked();
}

fn video_folder(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let dir = r"C:\clips";
    let fs = FakeFs::new();
    // `slow`: Quick Look's player (the fake host) never gets its first frame, so the loading
    // placeholder stays, as it does until a real video's first frame comes in.
    fs.insert_dir(
        dir,
        vec![Entry::new("slow-trip.mp4", EntryKind::File, 4096, None, 0)],
    );
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), dir);
    wait_until(cx, &view, "load", loaded(dir));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    (view, cx)
}

/// While a video's frame loads, the side pane shows the picture-style placeholder filling the
/// media frame, not the text-line skeleton.
#[gpui::test]
fn a_loading_video_shows_the_picture_placeholder_in_the_pane(cx: &mut TestAppContext) {
    let (view, cx) = video_folder(cx);
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    video_loading(&view, cx);
    let frame = cx.debug_bounds("media-placeholder").expect("placeholder");
    let icon = cx.debug_bounds("media-placeholder-icon").expect("icon");
    assert!(frame.contains(&icon.center()), "the icon sits in the frame");
    assert!(icon.size.width <= px(48.) && icon.size.width >= px(32.));
    assert!(cx.debug_bounds("preview-skeleton").is_none());
}

/// The same in Quick Look.
#[gpui::test]
fn a_loading_video_shows_the_picture_placeholder_in_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = video_folder(cx);
    cx.simulate_keystrokes("down space");
    assert!(view.update(cx, |v, _| v.quick_look.open));
    wait_until_app(cx, &view, "previewed", previewed);
    video_loading(&view, cx);
    let stage = cx.debug_bounds("ql-stage").expect("Quick Look is drawn");
    let frame = cx
        .debug_bounds("media-placeholder")
        .expect("the placeholder is drawn");
    assert!(cx.debug_bounds("preview-skeleton").is_none());
    let icon = cx.debug_bounds("media-placeholder-icon").expect("icon");
    assert!(
        (icon.center().x - frame.center().x).abs() < px(2.),
        "centered"
    );
    assert!(frame.size.width > stage.size.width * 0.8, "fills the stage");
    assert!(frame.size.height > stage.size.height * 0.8);
}

/// A folder's details stay in the side pane while its contents load and after they come in, in
/// the same place: they used to show only until the contents replaced them (#290).
#[gpui::test]
fn a_folder_keeps_its_details_beside_its_contents(cx: &mut TestAppContext) {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![Entry::new("docs", EntryKind::Dir, 0, Some(at), 0x10).with_created(Some(at))],
    );
    // Joined as the preview joins it: on Linux `C:\p` is a folder name of its own.
    let docs = Path::new(r"C:\p").join("docs");
    fs.insert_dir(
        &docs,
        vec![Entry::new("a.txt", EntryKind::File, 5, None, 0)],
    );
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    fs.hang(&docs);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert!(view.update(cx, |v, cx| !previewed(v, cx)), "still loading");
    let loading = bounds(cx, "pane-info-value-0");
    fs.release(&docs);
    wait_until_app(cx, &view, "previewed", previewed);
    cx.run_until_parked();
    assert!(view.update(cx, |v, cx| matches!(
        v.preview.read(cx).shown().map(|p| &p.body),
        Some(PreviewBody::Folder { .. })
    )));
    assert_eq!(bounds(cx, "pane-info-value-0"), loading, "details stay put");
}

/// A previewed folder lists what its own listing would: dot names only while they don't count as
/// hidden or hidden items are shown, and protected system files only with their own setting. It is
/// listed again when the settings change.
#[gpui::test]
fn a_previewed_folder_hides_what_the_list_would(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("docs")]);
    fs.insert_dir(
        Path::new(r"C:\p").join("docs"),
        vec![
            file(".env", 1),
            Entry::new("hidden.txt", EntryKind::File, 1, None, 0x2),
            file("plain.txt", 1),
            Entry::new("system.ini", EntryKind::File, 1, None, 0x6),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    let change = |cx: &mut VisualTestContext, show_hidden: bool, show_protected: bool| {
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| {
                        st.preview_pane = true;
                        st.hide_dotfiles = true;
                        st.show_hidden = show_hidden;
                        st.show_protected = show_protected;
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
    };
    change(cx, false, false);
    cx.simulate_keystrokes("down");
    let listed = |v: &Explorer, cx: &App| -> Vec<String> {
        let body = v.preview.read(cx).shown().map(|p| &p.body);
        if let Some(PreviewBody::Folder { entries, .. }) = body {
            entries.iter().map(|e| e.name.to_string()).collect()
        } else {
            Vec::new()
        }
    };
    wait_until_app(cx, &view, "previewed", |v, cx| !listed(v, cx).is_empty());
    assert_eq!(view.update(cx, |v, cx| listed(v, cx)), ["plain.txt"]);

    change(cx, true, false);
    wait_until_app(cx, &view, "hidden items shown", |v, cx| {
        listed(v, cx) == [".env", "hidden.txt", "plain.txt"]
    });
    change(cx, true, true);
    wait_until_app(cx, &view, "protected files shown", |v, cx| {
        listed(v, cx) == [".env", "hidden.txt", "plain.txt", "system.ini"]
    });
}

/// Waits until the Info list's row `label` says `want`.
fn wait_info(cx: &mut VisualTestContext, label: &str, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if info_value(cx, label).as_deref() == Some(want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label} = {want}: {:?}",
            info_rows(cx)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A previewed folder's details list its size, everything inside it. With "Calculate folder
/// sizes" off nothing is walked until asked (#991): the size row says "Calculate", and a click
/// works it out in the background for that one folder, "Calculating…" meanwhile. Moving on to
/// another item stops it, and its result never reaches the item that is shown by then. A size
/// worked out once shows at once when the folder is previewed again.
#[gpui::test]
fn a_previewed_folder_lists_its_total_size(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![
            Entry::new("docs", EntryKind::Dir, 0, None, 0x10),
            Entry::new("z.txt", EntryKind::File, 7, None, 0),
        ],
    );
    // Joined as the walk joins them: on Linux `C:\p` is a folder name of its own.
    let docs = Path::new(r"C:\p").join("docs");
    let sub = docs.join("sub");
    fs.insert_dir(
        &docs,
        vec![
            Entry::new("a.txt", EntryKind::File, 5, None, 0),
            Entry::new("sub", EntryKind::Dir, 0, None, 0x10),
        ],
    );
    fs.insert_dir(
        &sub,
        vec![Entry::new("b.bin", EntryKind::File, 1000, None, 0)],
    );
    // Hung before the window opens: the list's own walk (on by default until it is turned off
    // below) would otherwise have measured "docs" at once and left its size in the cache, which
    // the pane's walk then takes without reading anything.
    fs.hang(&sub);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    // The list's own sizes are off: this is the pane's walk alone.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.folder_sizes = false, cx));
    });
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
    let size = t!("col.size").to_string();
    let calculate = t!("sel.calculate").to_string();
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    // Not worked out until asked: still so once everything has settled.
    wait_info(cx, &size, &calculate);
    cx.run_until_parked();
    assert_eq!(info_value(cx, &size).as_deref(), Some(calculate.as_str()));
    // The walk waits inside the subfolder.
    click_drawn(cx, "pane-calculate-size");
    wait_info(cx, &size, &t!("props.calculating"));
    // Another item is selected: its own size shows, and the walk for the folder is dropped.
    cx.simulate_keystrokes("down");
    wait_info(cx, &size, &arke_core::format::format_size(7));
    fs.release(&sub);
    cx.run_until_parked();
    assert_eq!(
        info_value(cx, &size).as_deref(),
        Some(arke_core::format::format_size(7).as_str()),
        "the folder's late result doesn't land on the file"
    );
    // Back on the folder: worked out meanwhile (the walks under way, the list's started before
    // its sizes were turned off and the pane's, went on once released and kept the total they
    // finished), so it shows without asking.
    cx.simulate_keystrokes("up");
    wait_info(cx, &size, &arke_core::format::format_size(1005));
}
