// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Small helpers the test files share: drawing, looking, clicking, keys, settings and waiting.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::fake::FakeFs;
use gpui::{
    App, Bounds, Entity, Focusable as _, Modifiers, MouseButton, Pixels, Point, TestAppContext,
    VisualTestContext,
};

use super::{loaded, wait_until};
use crate::explorer::{Explorer, PreviewBody};
use crate::settings::{Settings, SettingsStore};
use crate::workspace::Workspace;

/// Waits, running the app, until `done`.
pub(super) fn wait(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Draws frames until `done`, for what follows a frame and then arrives from the background.
pub(super) fn draw_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        refresh(cx);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// Draws one frame, so debug bounds follow the latest state.
pub(super) fn draw(cx: &mut VisualTestContext) {
    frames(cx, 1);
}

/// Draws three frames.
pub(super) fn refresh(cx: &mut VisualTestContext) {
    frames(cx, 3);
}

/// Draws four frames.
pub(super) fn settle(cx: &mut VisualTestContext) {
    frames(cx, 4);
}

/// Draws only the frames the app asks for by itself, until it asks for none.
pub(super) fn come_to_rest(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    let mut frames = 0;
    while cx.update(gpui::Window::simulate_next_frame) > 0 {
        cx.run_until_parked();
        frames += 1;
        assert!(frames < 30, "the window comes to rest");
    }
}

/// Whether `selector` was drawn in the last frame.
pub(super) fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(selector.to_owned().leak()).is_some()
}

/// Where `selector` was drawn in the last frame; it must be.
pub(super) fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    cx.debug_bounds(selector.to_owned().leak())
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
}

/// A press and release of the left button at `at`.
pub(super) fn click_at(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// [`click_at`], then [`settle`].
pub(super) fn click_at_and_settle(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
}

/// A press and release of the right button at `at`.
pub(super) fn right_click_at(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

/// A double click at `at`, as the platform reports one: a click, then a press and release that
/// count two.
pub(super) fn double_click_at(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
}

/// Lets go of the left button at `at`.
pub(super) fn mouse_up_at(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// Clicks the middle of what `selector` draws, then [`settle`].
pub(super) fn click_and_settle(cx: &mut VisualTestContext, selector: &str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::none());
    settle(cx);
}

/// Draws a frame, then clicks the middle of what `selector` draws.
pub(super) fn draw_and_click(cx: &mut VisualTestContext, selector: &str) {
    draw(cx);
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

/// Releases `key`, which `simulate_keystrokes` (a press only) doesn't send.
pub(super) fn key_up(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

/// Presses and releases `key`, as a person does: GPUI presses the focused control on the release
/// of Space or Enter.
pub(super) fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    key_up(cx, key);
}

/// Presses `keys`, then [`refresh`].
pub(super) fn key(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    refresh(cx);
}

/// The settings as they are now.
pub(super) fn current(cx: &mut VisualTestContext) -> Settings {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.clone())
}

/// Changes the settings and lets the app react.
pub(super) fn change(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings)) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx)));
    cx.run_until_parked();
}

/// [`change`], then [`settle`].
pub(super) fn change_and_settle(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings)) {
    change(cx, f);
    settle(cx);
}

/// Turns single click on or off, as the settings hand it to the app.
pub(super) fn single_click(on: bool, cx: &TestAppContext) {
    cx.update(|cx| {
        crate::prefs::apply(
            &Settings {
                single_click: on,
                ..Settings::default()
            },
            cx,
        );
    });
}

pub(super) fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// `name` in `C:\w`.
pub(super) fn in_w(name: &str) -> PathBuf {
    PathBuf::from(r"C:\w").join(name)
}

/// Each of `paths` as a folder with one file.
pub(super) fn folders(paths: &[&str]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    for path in paths {
        fs.insert_many(*path, 1);
    }
    fs
}

/// The parts of a tree path, joined.
pub(super) fn sep(parts: &[&str]) -> String {
    parts.join(&arke_core::tree::SEP.to_string())
}

/// Opens a tab on each of `paths` after the others and waits for each to list.
pub(super) fn open_tabs(ws: &Entity<Workspace>, cx: &mut VisualTestContext, paths: &[&str]) {
    for path in paths {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(p(path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, path, loaded(path));
    }
}

/// Turns the preview pane on (through settings, like the toolbar button) in a window wide enough
/// for it.
pub(super) fn show_preview_pane(cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(gpui::px(1500.), gpui::px(800.)));
    change(cx, |st| st.preview_pane = true);
}

/// Whether the preview has something loaded to show.
pub(super) fn previewed(v: &Explorer, cx: &App) -> bool {
    v.preview
        .read(cx)
        .shown()
        .is_some_and(|p| !matches!(p.body, PreviewBody::Loading(_)))
}

/// The text the preview shows, once it has loaded.
pub(super) fn shown_text(v: &Explorer, cx: &App) -> Option<String> {
    v.preview.read(cx).shown()?.body.text()
}

/// Whether `view`'s search box has the keyboard.
pub(super) fn searching(cx: &mut VisualTestContext, view: &Entity<Explorer>) -> bool {
    cx.update(|window, cx| {
        view.read(cx)
            .filter_input_for_test()
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    })
}
