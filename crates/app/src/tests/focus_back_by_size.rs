// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: going up with folder sizes on and the list sorted by size (#161).

use super::*;

/// Going up selects the folder we came from. The folder sizes then arrive and re-sort the list,
/// which moves that folder: it has to stay selected, and the cursor has to follow it.
#[gpui::test]
fn the_folder_we_came_from_stays_selected_while_sizes_re_sort_the_list(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let root = Path::new(r"C:\sz");
    let subs: Vec<String> = (0..40).map(|i| format!("d{i:02}")).collect();
    fs.insert_dir(root, subs.iter().map(|n| dir(n)).collect());
    for (i, name) in subs.iter().enumerate() {
        // "d05" is the smallest, so sorting by size moves it from row 5 to an end of the list.
        let bytes = if name == "d05" { 1 } else { 1000 + i as u64 };
        fs.insert_dir(root.join(name), vec![file("x", bytes)]);
    }
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::default(), r"C:\sz");
    wait_until(cx, &view, "load", loaded(r"C:\sz"));
    let spec = SortSpec::by(SortColumn::Size, false, false);
    view.update(cx, |v, cx| v.set_sort(spec, cx));
    wait_until(cx, &view, "sizes", |v| !v.folder_sizes_computing());

    // Into d05 and back up.
    let d05 = root.join("d05");
    view.update(cx, |v, cx| {
        v.navigate(d05.clone(), NavKind::New, cx);
    });
    wait_until(
        cx,
        &view,
        "d05",
        loaded(d05.to_str().expect("a UTF-8 path")),
    );
    cx.simulate_keystrokes("alt-up");
    wait_until(cx, &view, "back up", loaded(r"C:\sz"));
    wait_until(cx, &view, "sizes again", |v| !v.folder_sizes_computing());
    cx.run_until_parked();

    view.update(cx, |v, _| {
        let order = names(v);
        let ix = order
            .iter()
            .position(|n| n == "d05")
            .expect("d05 is listed");
        assert_ne!(ix, 5, "sorting by size moved it");
        assert!(
            v.selection.names().any(|n| &**n == "d05"),
            "d05 stays selected after the sizes re-sorted the list"
        );
        assert_eq!(v.cursor, Some(ix), "the cursor follows it");
    });
}
