// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke in a browser, for its website (`web/README.md`): the start, without a command line and
//! with the page's fonts, and what the page asks of the window. [`page`] is what the page calls.

use std::borrow::Cow;
use std::path::PathBuf;

use parking_lot::Mutex;

use crate::cli::{Args, parse_args_from};

mod page;

thread_local! {
    static APP: std::cell::RefCell<Option<gpui::AsyncApp>> = const { std::cell::RefCell::new(None) };
    static ON_CAPTION: std::cell::RefCell<Option<Box<dyn Fn(&'static str)>>> =
        const { std::cell::RefCell::new(None) };
}

/// What the page does when one of the window's three buttons is pressed.
pub fn on_caption(does: impl Fn(&'static str) + 'static) {
    ON_CAPTION.set(Some(Box::new(does)));
}

/// One of the window's three buttons was pressed.
pub(crate) fn caption(area: gpui::WindowControlArea) {
    let name = match area {
        gpui::WindowControlArea::Min => "min",
        gpui::WindowControlArea::Max => "max",
        gpui::WindowControlArea::Close => "close",
        _ => return,
    };
    ON_CAPTION.with_borrow(|does| {
        if let Some(does) = does {
            does(name);
        }
    });
}

/// Runs `f` on the explorer the visitor uses.
fn with_explorer<R>(
    f: impl FnOnce(
        &mut crate::explorer::Explorer,
        &mut gpui::Window,
        &mut gpui::Context<crate::explorer::Explorer>,
    ) -> R,
) -> Option<R> {
    let app = APP.with_borrow(Clone::clone)?;
    app.update(|cx| {
        let window = crate::app_windows::last_window(cx)?;
        window
            .update(cx, |workspace, window, cx| {
                let view = workspace.active_view().clone();
                view.update(cx, |explorer, cx| f(explorer, window, cx))
            })
            .ok()
    })
}

/// The folder shown and the paths of what is selected in it, at most `most` of them.
pub fn selected(most: usize) -> (Option<PathBuf>, Vec<PathBuf>) {
    with_explorer(|explorer, _, _| {
        let folder = explorer.current_path().map(PathBuf::from);
        (folder, explorer.selected_paths(most))
    })
    .unwrap_or_default()
}

/// Puts `paths` in the Recycle Bin, as if the visitor had deleted them in the window.
pub fn delete(paths: Vec<PathBuf>) {
    with_explorer(|explorer, window, cx| {
        explorer.delete_dropped(paths, true, window, cx);
    });
}

/// Takes back the last thing done.
pub fn undo() {
    with_explorer(|explorer, window, cx| {
        explorer.undo_file_op(&crate::explorer::UndoFileOp, window, cx);
    });
}

/// Draws the window once more, for a page that wants a copy of it.
pub fn redraw() {
    if let Some(app) = APP.with_borrow(Clone::clone) {
        app.update(|cx| cx.refresh_windows());
    }
}

/// Whether there is something to take back.
pub fn can_undo() -> bool {
    with_explorer(|_, _, cx| crate::explorer::UndoHistory::last(cx).is_some()).unwrap_or(false)
}

/// Goes to the folder `path` is in and selects it.
pub fn reveal(path: &std::path::Path) {
    let Some((folder, name)) = arke_core::path::folder_and_name(path) else {
        return;
    };
    with_explorer(|explorer, _, cx| {
        explorer.navigate_selecting(folder, arke_core::NavKind::New, Some(name.into()), cx);
    });
}

static FONTS: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static LOCALE: Mutex<String> = Mutex::new(String::new());

/// Adds a font to load at the start.
pub fn add_font(bytes: Vec<u8>) {
    FONTS.lock().push(bytes);
}

static UTC_OFFSET: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Seconds the page's clock is ahead of UTC.
pub(crate) fn utc_offset<T: From<i32>>() -> T {
    UTC_OFFSET.load(std::sync::atomic::Ordering::Relaxed).into()
}

/// Sets [`utc_offset`]; before [`start`].
pub fn set_utc_offset(seconds: i32) {
    UTC_OFFSET.store(seconds, std::sync::atomic::Ordering::Relaxed);
}

/// The language the page is in.
pub(crate) fn locale() -> String {
    LOCALE.lock().clone()
}

/// Before the first window: a browser gives a page no fonts of the system.
pub(crate) fn load_fonts(cx: &gpui::App) {
    APP.set(Some(cx.to_async()));
    let fonts: Vec<Cow<'static, [u8]>> = std::mem::take(&mut *FONTS.lock())
        .into_iter()
        .map(Cow::Owned)
        .collect();
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        log::error!("cannot load the fonts: {error:#}");
    }
    crate::theme::set_system_fonts(Some("Inter"), Some("Inter"));
}

/// Opens a window on `folder`, or where the settings say without one.
pub fn start(folder: &str, locale: &str) {
    *LOCALE.lock() = locale.to_owned();
    crate::text_input::set_edit_labels(crate::cli::edit_label);
    crate::app_main(Args {
        path: (!folder.is_empty()).then(|| PathBuf::from(folder)),
        resident: false,
        ..parse_args_from(std::iter::empty())
    });
}
