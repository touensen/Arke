// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: folder sizes and sorting by size or type.

use super::*;

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn folder_sizes_are_computed_in_the_background(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\z", vec![dir("big"), dir("empty"), file("f.txt", 7)]);
    fs.insert_dir(r"C:\z\big", vec![dir("deep"), file("a", 1000)]);
    fs.insert_dir(r"C:\z\big\deep", vec![file("b", 24)]);
    fs.insert_dir(r"C:\z\empty", vec![]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\z");
    wait_until(cx, &view, "load", loaded(r"C:\z"));
    wait_until(cx, &view, "folder sizes", |v| {
        matches!(v.folder_size("big"), FolderSize::Known { fresh: true, .. })
            && matches!(
                v.folder_size("empty"),
                FolderSize::Known { fresh: true, .. }
            )
    });
    view.update(cx, |v, _| {
        assert_eq!(
            v.folder_size("big"),
            FolderSize::Known {
                bytes: 1024,
                fresh: true
            }
        );
        assert_eq!(
            v.folder_size("f.txt"),
            FolderSize::Unknown,
            "files have no folder size"
        );
    });
    // Selected total size includes folders.
    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(view.update(cx, |v, _| v.selected_size()), Some(1031));
}

/// Opening a folder measures the subfolders on screen, not all of them: the rest follow when
/// scrolled to, or all at once when sorting by size needs them.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn only_folders_on_screen_are_measured_until_needed(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    let root = Path::new(r"C:\dirs");
    let subs: Vec<String> = (0..300).map(|i| format!("d{i:03}")).collect();
    fs.insert_dir(root, subs.iter().map(|n| dir(n)).collect());
    for name in &subs {
        fs.insert_dir(root.join(name), vec![file("x", 10)]);
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\dirs");
    wait_until(cx, &view, "load", loaded(r"C:\dirs"));
    let known = |name: &'static str| {
        move |v: &Explorer| {
            v.folder_size(name)
                == FolderSize::Known {
                    bytes: 10,
                    fresh: true,
                }
        }
    };
    wait_until(cx, &view, "first row measured", known("d000"));
    wait_until(cx, &view, "on-screen rows done", |v| {
        !v.folder_sizes_computing()
    });
    let reads = fs.read_dir_calls();
    view.update(cx, |v, _| {
        assert_eq!(
            v.folder_size("d299"),
            FolderSize::Computing,
            "off screen: not yet"
        );
        assert!(reads < 1 + 300, "walked {reads} folders for one screen");
    });

    // Scrolled to the end: those get measured.
    cx.simulate_keystrokes("end");
    wait_until(cx, &view, "last row measured", known("d299"));

    // Sorting by size needs them all.
    let spec = SortSpec::by(SortColumn::Size, false, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "all measured", |v| {
        !v.folder_sizes_computing()
            && subs
                .iter()
                .all(|n| matches!(v.folder_size(n), FolderSize::Known { fresh: true, .. }))
    });
}

/// Going back to a folder, or into a subfolder that was measured on the way, shows sizes right
/// away instead of walking the same tree again. A change seen inside a folder makes the folders
/// above it compute again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn recent_folder_sizes_are_reused_instead_of_walking_again(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\z", vec![dir("big"), file("f.txt", 7)]);
    fs.insert_dir(r"C:\z\big", vec![dir("deep"), file("a", 1000)]);
    fs.insert_dir(r"C:\z\big\deep", vec![dir("deeper"), file("b", 24)]);
    fs.insert_dir(r"C:\z\big\deep\deeper", vec![file("c", 1)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\z");
    wait_until(cx, &view, "load", loaded(r"C:\z"));
    let known = |name: &'static str, bytes: u64| {
        move |v: &Explorer| v.folder_size(name) == FolderSize::Known { bytes, fresh: true }
    };
    wait_until(cx, &view, "folder sizes", known("big", 1025));

    // Into the subfolder: its own subfolder was measured on the way.
    let reads = fs.read_dir_calls();
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\z\big"), NavKind::New, cx);
    });
    wait_until(cx, &view, "big", loaded(r"C:\z\big"));
    wait_until(cx, &view, "deep known", known("deep", 25));
    assert_eq!(fs.read_dir_calls() - reads, 1, "only the listing, no walk");

    // Back up: the size from a moment ago is used as it is.
    let reads = fs.read_dir_calls();
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\z"), NavKind::New, cx);
    });
    wait_until(cx, &view, "back in z", loaded(r"C:\z"));
    wait_until(cx, &view, "big reused", known("big", 1025));
    assert_eq!(fs.read_dir_calls() - reads, 1, "only the listing, no walk");

    // Something changes inside big while it is shown: going back up computes it again.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\z\big"), NavKind::New, cx);
    });
    wait_until(cx, &view, "big again", loaded(r"C:\z\big"));
    let big = Path::new(r"C:\z\big");
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(big) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    fs.add_file(big, "more", 5000);
    fs.emit_changed(big, &["more"]);
    wait_until(cx, &view, "new file listed", |v| {
        names(v).contains(&"more".to_owned())
    });
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\z"), NavKind::New, cx);
    });
    wait_until(cx, &view, "z after the change", loaded(r"C:\z"));
    wait_until(cx, &view, "big recomputed", known("big", 6025));

    // F5 walks again even when the sizes are recent.
    let reads = fs.read_dir_calls();
    cx.simulate_keystrokes("f5");
    wait_until(cx, &view, "refreshed", |v| {
        !v.folder_sizes_computing() && known("big", 6025)(v)
    });
    assert!(fs.read_dir_calls() - reads > 1, "F5 walks the subfolders");
}

/// #1349: files taken out of a folder deep inside one of the rows, seen by another tab's watcher
/// (which marks the cached sizes of that folder and everything above it out of date), show in this
/// row's size without going away and back or pressing F5.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_change_deep_inside_a_row_updates_its_size(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\z", vec![dir("big")]);
    fs.insert_dir(r"C:\z\big", vec![dir("deep"), file("a", 1000)]);
    fs.insert_dir(r"C:\z\big\deep", vec![file("b", 24)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\z");
    wait_until(cx, &view, "load", loaded(r"C:\z"));
    let known = |bytes: u64| {
        move |v: &Explorer| v.folder_size("big") == FolderSize::Known { bytes, fresh: true }
    };
    wait_until(cx, &view, "folder size", known(1024));

    fs.remove(Path::new(r"C:\z\big\deep"), "b");
    cx.update(|_, cx| {
        crate::explorer::outdate_sizes(std::iter::once(PathBuf::from(r"C:\z\big\deep")), cx);
    });
    wait_until(cx, &view, "the size without the file", known(1000));
}

/// #161: something changed in a folder while you were in it. Going back up to its parent sorted by
/// size keeps the folder selected and on screen while its size is computed again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn going_up_in_a_size_sorted_folder_keeps_the_folder_on_screen(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    let root = r"C:\s";
    let inside = Path::new(r"C:\s\f40");
    // Size order is the reverse of name order.
    let names_in: Vec<String> = (0..80).map(|i| format!("f{i:02}")).collect();
    fs.insert_dir(root, names_in.iter().map(|n| dir(n)).collect());
    for (i, n) in names_in.iter().enumerate() {
        let path = format!(r"{root}\{n}");
        fs.insert_dir(&path, vec![file("x", (i as u64 + 1) * 1000)]);
        fs.set_delay(path, Duration::from_millis(15));
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), root);
    let height = gpui::px(500.);
    cx.simulate_resize(gpui::size(gpui::px(1000.), height));
    wait_until(cx, &view, "load", loaded(root));
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Size, false, false), cx);
    });
    let sized = |v: &Explorer| {
        names(v).first().map(String::as_str) == Some("f79")
            && (0..80).all(|i| {
                matches!(
                    v.folder_size(&format!("f{i:02}")),
                    FolderSize::Known { fresh: true, .. }
                )
            })
    };
    wait_until(cx, &view, "sizes known", sized);

    view.update(cx, |v, cx| {
        v.navigate(inside.to_path_buf(), NavKind::New, cx);
    });
    wait_until(cx, &view, "inside", loaded(r"C:\s\f40"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(inside) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    fs.add_file(inside, "y", 1);
    fs.emit_changed(inside, &["y"]);
    wait_until(cx, &view, "change seen", |v| names(v).len() == 2);

    cx.simulate_keystrokes("alt-up");
    wait_until(cx, &view, "back up", loaded(root));
    // While it is computed again, the folder keeps its last size and its place.
    cx.run_until_parked();
    let place = |v: &Explorer| names(v).iter().position(|n| n == "f40");
    assert_eq!(view.update(cx, |v, _| place(v)), Some(39));
    wait_until(cx, &view, "sizes again", sized);
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("f40")
    );
    let at = cx.debug_bounds("name:f40");
    assert!(
        at.is_some_and(|b| b.top() >= gpui::px(0.) && b.bottom() <= height),
        "the folder we came from is on screen: {at:?}"
    );
}

/// Sorting by size before the folder sizes are known: the rows stay where they are while sizes
/// come in, and the list reorders once, when the last one is known (it used to reorder as each
/// arrived, so rows kept jumping).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sorting_by_size_reorders_once_when_sizes_are_done(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    let root = Path::new(r"C:\q");
    fs.insert_dir(
        root,
        vec![dir("a-small"), dir("b-big"), dir("c-tiny"), dir("d-mid")],
    );
    fs.insert_dir(r"C:\q\a-small", vec![file("x", 10)]);
    fs.insert_dir(r"C:\q\b-big", vec![file("x", 900)]);
    fs.insert_dir(r"C:\q\c-tiny", vec![file("x", 1)]);
    fs.insert_dir(r"C:\q\d-mid", vec![file("x", 300)]);
    // No size is known when the sort starts; the last folder stays slow after the others.
    for name in ["a-small", "b-big", "c-tiny", "d-mid"] {
        fs.hang(format!(r"C:\q\{name}"));
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    // The worker reads the folders one at a time, in the order they were asked for, which is the
    // list's order at that moment. Sorted by size with no size known, the list is in reverse name
    // order (a tie falls back to the name, flipped for a descending sort), so asking after the sort
    // would put the folder that stays hung first and block the others behind it. Asking happens
    // when the rows are drawn, after a background check of the drive (a thread) has answered:
    // wait for it, so the order is always the name order the rows had.
    wait_until(cx, &view, "all four handed to the size worker", |v| {
        v.folder_sizes_pending() == 4
    });
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Size, false, false), cx);
    });
    cx.run_until_parked();
    let before = view.update(cx, |v, _| names(v));
    for name in ["a-small", "b-big", "c-tiny"] {
        fs.release(Path::new(&format!(r"C:\q\{name}")));
    }
    let sized = |v: &Explorer, n: &str| matches!(v.folder_size(n), FolderSize::Known { .. });
    // Once in a dozen full runs this timed out on a busy machine; the state then says why.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !view.update(cx, |v, _| {
        ["a-small", "b-big", "c-tiny"].iter().all(|n| sized(v, n))
    }) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the quick ones: {} ({} reads; known: {:?})",
            view.update(cx, |v, _| v.folder_sizes_state()),
            fs.read_dir_calls(),
            view.update(cx, |v, _| ["a-small", "b-big", "c-tiny", "d-mid"]
                .map(|n| (n, v.folder_size(n))))
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| names(v)),
        before,
        "rows keep their places while a size is still coming"
    );
    fs.release_all();
    wait_until(cx, &view, "sorted once all are known", |v| {
        names(v) == ["b-big", "d-mid", "a-small", "c-tiny"]
    });
}

#[expect(
    clippy::too_many_lines,
    reason = "One scenario end to end: sizes arrive in the background while the sort is applied"
)]
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sorting_by_size_uses_folder_sizes(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    let root = Path::new(r"C:\q");
    fs.insert_dir(
        root,
        vec![
            dir("a-small"),
            dir("b-big"),
            dir("c-mid"),
            file("f.bin", 500),
        ],
    );
    fs.insert_dir(r"C:\q\a-small", vec![file("x", 10)]);
    fs.insert_dir(r"C:\q\b-big", vec![dir("deep"), file("x", 900)]);
    fs.insert_dir(r"C:\q\b-big\deep", vec![file("y", 100)]);
    fs.insert_dir(r"C:\q\c-mid", vec![file("x", 300)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    let all_sized = |v: &Explorer| {
        ["a-small", "b-big", "c-mid"]
            .iter()
            .all(|n| matches!(v.folder_size(n), FolderSize::Known { fresh: true, .. }))
    };
    wait_until(cx, &view, "folder sizes", all_sized);
    cx.simulate_keystrokes("c");
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("c-mid")
    );

    // Largest first: folders trail a descending sort, like File Explorer.
    let mut spec = SortSpec::by(SortColumn::Size, false, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "sort by size", |v| {
        names(v) == ["f.bin", "b-big", "c-mid", "a-small"]
    });
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)).as_deref(),
        Some("c-mid"),
        "selection should follow the item"
    );
    // Always first (#499): the folders lead the descending sort too.
    spec.always_first = true;
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "folders always first", |v| {
        names(v) == ["b-big", "c-mid", "a-small", "f.bin"]
    });
    spec.always_first = false;
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "folders before files again", |v| {
        names(v) == ["f.bin", "b-big", "c-mid", "a-small"]
    });
    spec.ascending = true;
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "smallest first", |v| {
        names(v) == ["a-small", "c-mid", "b-big", "f.bin"]
    });
    // Mixed: folders and files compared by size together.
    spec.mixed = true;
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "mixed", |v| {
        names(v) == ["a-small", "c-mid", "f.bin", "b-big"]
    });
    spec.mixed = false;
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "not mixed", |v| {
        names(v) == ["a-small", "c-mid", "b-big", "f.bin"]
    });

    // List changed (one more folder): others stay sorted by size; the new one counts as 0 until
    // computed.
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(root) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    fs.insert_dir(r"C:\q\d-new", vec![]);
    fs.add_entry(root, dir("d-new"));
    fs.emit_changed(root, &["d-new"]);
    wait_until(
        cx,
        &view,
        "still sorted by size after a folder is added",
        |v| names(v) == ["d-new", "a-small", "c-mid", "b-big", "f.bin"],
    );
    // The new folder gets computed on its own, without F5.
    wait_until(cx, &view, "new folder computed", |v| {
        v.folder_size("d-new")
            == FolderSize::Known {
                bytes: 0,
                fresh: true,
            }
    });
    // Something was added directly in a subfolder (mtime changed): only that one is recomputed.
    let later = std::time::SystemTime::now();
    fs.add_file(Path::new(r"C:\q\a-small"), "more", 5000);
    fs.add_entry(
        root,
        Entry::new("a-small", EntryKind::Dir, 0, Some(later), 0),
    );
    fs.emit_changed(root, &["a-small"]);
    wait_until(cx, &view, "changed folder recomputed", |v| {
        v.folder_size("a-small")
            == FolderSize::Known {
                bytes: 5010,
                fresh: true,
            }
    });
    // F5 recomputes everything; order unchanged.
    cx.simulate_keystrokes("f5");
    wait_until(cx, &view, "after refresh", |v| {
        v.folder_size("d-new")
            == FolderSize::Known {
                bytes: 0,
                fresh: true,
            }
            && all_sized(v)
            // a-small just grew by 5000 bytes, so it sorts last.
            && names(v) == ["d-new", "c-mid", "b-big", "a-small", "f.bin"]
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn size_order_follows_the_folder_being_shown(cx: &mut TestAppContext) {
    use crate::explorer::FolderSize;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q", vec![dir("a-small"), dir("b-big")]);
    fs.insert_dir(r"C:\q\a-small", vec![file("x", 10)]);
    fs.insert_dir(r"C:\q\b-big", vec![file("x", 1000)]);
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    // The sort has to travel with the tab into the next folders (per-tab views)
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.remember_folder_views = false, cx);
        });
    });
    let spec = SortSpec::by(SortColumn::Size, true, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "sorted by size", |v| {
        !v.folder_sizes_computing() && names(v) == ["a-small", "b-big"]
    });

    // Another folder: sizes from the previous folder don't leak onto same-named subfolders.
    fs.insert_dir(r"C:\r", vec![dir("b-big"), dir("z")]);
    fs.insert_dir(r"C:\r\b-big", vec![file("x", 1)]);
    fs.insert_dir(r"C:\r\z", vec![file("x", 50)]);
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\r"), NavKind::New, cx);
    });
    wait_until(cx, &view, "changed folder", loaded(r"C:\r"));
    wait_until(cx, &view, "sizes in the new folder", |v| {
        v.folder_size("b-big")
            == FolderSize::Known {
                bytes: 1,
                fresh: true,
            }
            && names(v) == ["b-big", "z"]
    });

    // Same for large lists (sorted in the background).
    let many = Path::new(r"C:\many");
    fs.insert_many(many, 1500);
    fs.add_entry(many, dir("zz-small"));
    fs.add_entry(many, dir("zz-large"));
    fs.insert_dir(r"C:\many\zz-small", vec![file("x", 1)]);
    fs.insert_dir(r"C:\many\zz-large", vec![file("x", 9)]);
    view.update(cx, |v, cx| {
        v.navigate(many.to_path_buf(), NavKind::New, cx);
    });
    wait_until(cx, &view, "large list", loaded(r"C:\many"));
    wait_until(cx, &view, "large list sorted by size", |v| {
        names(v)[..2] == ["zz-small", "zz-large"]
    });
}

/// Windows' type names arrive after the folder was sorted by type: the list is ordered again by
/// the text the column shows then.
#[gpui::test]
fn type_order_follows_names_that_arrive_later(cx: &mut TestAppContext) {
    rust_i18n::set_locale("en");
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("b.bak", 1), file("a.dwg", 1)]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\t");
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Type, true, false), cx);
    });
    wait_until(cx, &view, "sorted by type", |v| {
        names(v) == ["b.bak", "a.dwg"]
    });
    arke_core::format::set_type_name("dwg", Some("AutoCAD Drawing"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while view.update(cx, |v, _| names(v)) != ["a.dwg", "b.bak"] {
        assert!(Instant::now() < deadline, "not sorted by the new names");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Type names that arrive while folder sizes are still being computed reorder a list sorted by
/// type at once: only a sort by size waits for the sizes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn type_order_does_not_wait_for_folder_sizes(cx: &mut TestAppContext) {
    rust_i18n::set_locale("en");
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\t6",
        vec![dir("slow"), file("b.bak", 1), file("a.zqw6", 1)],
    );
    fs.insert_dir(r"C:\t6\slow", vec![file("x", 1)]);
    fs.hang(r"C:\t6\slow");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\t6");
    wait_until(cx, &view, "load", loaded(r"C:\t6"));
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Type, true, false), cx);
    });
    let files = |v: &Explorer| {
        names(v)
            .into_iter()
            .filter(|n| n.contains('.'))
            .collect::<Vec<_>>()
    };
    wait_until(cx, &view, "sorted by type", |v| {
        files(v) == ["b.bak", "a.zqw6"]
    });
    wait_until(cx, &view, "a folder size computing", |v| {
        v.folder_sizes_computing()
    });
    arke_core::format::set_type_name("zqw6", Some("Aardvark Document"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while view.update(cx, |v, _| files(v)) != ["a.zqw6", "b.bak"] {
        assert!(Instant::now() < deadline, "waited for the folder size");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(view.update(cx, |v, _| v.folder_sizes_computing()));
    fs.release_all();
}

/// Sorted by size, the folder is relisted (the watcher lost track) while a size is still being
/// computed: the fresh listing knows no folder sizes, so it is sorted once with the sizes known
/// so far instead of showing the folders in name order until the last size comes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_relisting_while_sizes_compute_keeps_the_size_order(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let root = Path::new(r"C:\s6");
    // Size order is neither name order nor its reverse.
    fs.insert_dir(root, vec![dir("f0"), dir("f1"), dir("f2"), dir("f3")]);
    for (name, size) in [("f0", 200), ("f1", 400), ("f2", 100), ("f3", 300)] {
        fs.insert_dir(root.join(name), vec![file("x", size)]);
    }
    let by_size = ["f1", "f3", "f0", "f2"];
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\s6");
    wait_until(cx, &view, "load", loaded(r"C:\s6"));
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Size, false, false), cx);
    });
    wait_until(cx, &view, "sized", |v| {
        !v.folder_sizes_computing() && names(v) == by_size
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(root) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    // A new folder whose size takes a while.
    fs.insert_dir(root.join("g"), vec![file("x", 1)]);
    fs.hang(root.join("g"));
    fs.emit_changed(root, &["g"]);
    wait_until(cx, &view, "g computing", |v| {
        names(v).contains(&"g".to_owned()) && v.folder_sizes_computing()
    });
    let generation = view.update(cx, |v, _| v.model.as_ref().map(|m| m.generation));
    fs.emit(root, &arke_core::fs::WatchEvent::Rescan);
    wait_until(cx, &view, "relisted", |v| {
        v.model
            .as_ref()
            .is_some_and(|m| Some(m.generation) != generation && m.complete)
    });
    cx.run_until_parked();
    let known: Vec<String> = view.update(cx, |v, _| {
        names(v).into_iter().filter(|n| n != "g").collect()
    });
    assert_eq!(known, by_size);
    assert!(view.update(cx, |v, _| v.folder_sizes_computing()));
    fs.release_all();
}

/// A folder size walk that panics doesn't leave the list waiting forever: that folder is
/// unknown, the others are computed, and the list is sorted by size.
#[gpui::test]
fn a_folder_size_walk_that_panics_still_lets_the_list_sort(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q6", vec![dir("a-crash"), dir("b-small"), dir("c-big")]);
    fs.insert_dir(r"C:\q6\a-crash", vec![file("x", 50)]);
    fs.insert_dir(r"C:\q6\b-small", vec![file("x", 10)]);
    fs.insert_dir(r"C:\q6\c-big", vec![file("x", 900)]);
    fs.crash(r"C:\q6\a-crash");
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\q6");
    wait_until(cx, &view, "load", loaded(r"C:\q6"));
    view.update(cx, |v, cx| {
        v.set_sort(SortSpec::by(SortColumn::Size, false, false), cx);
    });
    wait_until(cx, &view, "sorted by the sizes found", |v| {
        !v.folder_sizes_computing() && names(v)[..2] == ["c-big", "b-small"]
    });
    assert_eq!(
        view.update(cx, |v, _| v.folder_size("a-crash")),
        crate::explorer::FolderSize::Unknown
    );
}
