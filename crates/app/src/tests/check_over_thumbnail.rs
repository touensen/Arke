// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Item check boxes in the Icons view (#746): the box sits in the tile's top-left corner, drawn
//! over a thumbnail that reaches it like File Explorer's, and a click on it toggles the item at
//! every icon size.

use gpui::{Bounds, Modifiers, Pixels, px};

use super::*;
use crate::media::MediaKey;
use crate::settings::SettingsStore;

const DIR: &str = r"C:\pics746";

/// Waits for the photo's thumbnail at the current icon size and returns its decoded width.
fn thumbnail_width(view: &Entity<Explorer>, cx: &mut VisualTestContext, keys: &str) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let width = view.update(cx, |v, cx| {
            let px = v.thumbnail_px();
            let entry = v.view()?.first()?.clone();
            let key = MediaKey::sized(Path::new(DIR), &entry, Some(px))?;
            v.media.read(cx).get(&key).map(|img| img.size(0).width.0)
        });
        if let Some(width) = width {
            return width;
        }
        assert!(Instant::now() < deadline, "no thumbnail at {keys}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Draw orders in the last frame: the check box's top quad, and the highest of the quads under its
/// middle (the tile's highlight and everything behind the tile).
fn box_and_under_orders(cx: &mut VisualTestContext, check: Bounds<Pixels>) -> (u32, u32) {
    let (scale, quads) = cx.update(|window, _| (window.scale_factor(), window.painted_quads()));
    let target = check.scale(scale);
    let (x, y) = (target.origin.x.0, target.origin.y.0);
    let (w, h) = (target.size.width.0, target.size.height.0);
    // Quad bounds are snapped to device pixels.
    let near = |a: f32, b: f32| (a - b).abs() <= 1.5;
    let is_box = |q: &gpui::Quad| {
        near(q.bounds.origin.x.0, x)
            && near(q.bounds.origin.y.0, y)
            && near(q.bounds.size.width.0, w)
            && near(q.bounds.size.height.0, h)
    };
    let middle = (x + w / 2., y + h / 2.);
    let holds_middle = |q: &gpui::Quad| {
        let b = q.bounds;
        b.origin.x.0 <= middle.0
            && middle.0 <= b.origin.x.0 + b.size.width.0
            && b.origin.y.0 <= middle.1
            && middle.1 <= b.origin.y.0 + b.size.height.0
    };
    // The box is several quads (its frame, its fill); the last drawn is the one seen.
    let on_top = quads
        .iter()
        .filter(|&q| is_box(q))
        .map(|q| q.order)
        .max()
        .expect("the check box is drawn");
    let under = quads
        .iter()
        .filter(|&q| !is_box(q) && holds_middle(q) && q.bounds.size.width.0 > w + 2.)
        .map(|q| q.order)
        .max()
        .expect("the tile's highlight under the box");
    (on_top, under)
}

/// The box is drawn over the thumbnail and a click on it toggles the item, at each of Explorer's
/// four icon sizes. A picture shares the draw order of the tile it lies on, and within one order
/// GPUI draws quads before pictures; so a box painted before the picture shares that order too and
/// is hidden under it, while one painted after it gets a later order than the tile's.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn check_box_draws_over_the_thumbnail(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(DIR, vec![file("photo.png", 100)]);
    fs.set_content(r"C:\pics746\photo.png", png_bytes(400, 400));
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.show_checkboxes = true, cx));
    });
    cx.run_until_parked();

    let mut on_picture = Vec::new();
    for keys in [
        "ctrl-shift-4",
        "ctrl-shift-3",
        "ctrl-shift-2",
        "ctrl-shift-1",
    ] {
        cx.simulate_keystrokes(keys);
        let width = thumbnail_width(&view, cx, keys);
        let check = cx
            .debug_bounds("item-check-0")
            .expect("the tile's check box");
        let visual = cx
            .debug_bounds("tile-visual-0")
            .expect("the tile's picture area");

        cx.simulate_click(check.center(), Modifiers::none());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(
            view.update(cx, |v, _| selected_names(v)),
            ["photo.png"],
            "a click on the box checks the item at {keys}"
        );
        // A thumbnail wider than an icon fills the picture area; where the box lies on it, the
        // box must come after it.
        let overlap = check.intersect(&visual);
        if width > 64 && overlap.size.width > px(2.) && overlap.size.height > px(2.) {
            let (on_top, under) = box_and_under_orders(cx, check);
            assert!(
                on_top > under,
                "the box is drawn under the thumbnail at {keys}: box {on_top}, tile {under}"
            );
            on_picture.push(keys);
        }

        cx.simulate_click(check.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(
            view.update(cx, |v, _| v.selection.is_empty()),
            "a second click unchecks the item at {keys}"
        );
    }
    assert!(
        on_picture.contains(&"ctrl-shift-1"),
        "the box lies on the extra large thumbnail: {on_picture:?}"
    );
}
