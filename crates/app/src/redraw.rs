// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Views redraw when the shared state they draw from changes.
//!
//! GPUI can keep a view's last frame and draw it again until the view is notified
//! (`AnyView::cached`). A view that reads state outside itself while drawing (a store, a global,
//! the list display preferences) then has to hear when that state changes, or it would show the
//! old state. Each view follows what it draws from once, in its constructor, with [`follow`], and
//! keeps the subscriptions it returns. What changes this state notifies its observers: a store
//! through `cx.notify()`, a global by being written with `cx.set_global` or `cx.update_global`
//! (never through interior mutability behind a shared read), the display preferences through
//! their setters in `prefs.rs`.
//!
//! Globals no view follows say why in `tests/source_checks.rs` (`drawn_globals_are_observed`), and
//! so does every process-wide static with interior mutability (`shared_state_is_listed`).

use gpui::{Context, Subscription};

/// Draws the window once more after the frame being drawn: for what a view learns only from that
/// frame's layout (a size, whether the tabs fit). `Window::refresh` does nothing while a frame is
/// drawn, so such a view would keep its old look until something else drew it (#2376).
pub(crate) fn after_this_frame(window: &gpui::Window) {
    window.on_next_frame(|window, _| window.refresh());
}

/// The shared state a view draws from, for [`follow`]; combine them with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stores(u32);

impl Stores {
    /// The settings (`SettingsStore`).
    pub(crate) const SETTINGS: Self = Self(1);
    /// The list display preferences (`prefs.rs`): the columns, their widths and order, the
    /// preview's size, dates and size units.
    pub(crate) const PREFS: Self = Self(1 << 1);
    /// The shelf (`ShelfStore`).
    pub(crate) const SHELF: Self = Self(1 << 2);
    /// The saved workspaces (`WorkspaceStore`).
    pub(crate) const WORKSPACES: Self = Self(1 << 3);
    /// The views remembered per folder (`FolderViewStore`).
    pub(crate) const FOLDER_VIEWS: Self = Self(1 << 4);
    /// The folders and files searched for (`SearchHistory`).
    pub(crate) const SEARCH_HISTORY: Self = Self(1 << 5);
    /// The search index and its service (`GlobalSearch`).
    pub(crate) const GLOBAL_SEARCH: Self = Self(1 << 6);
    /// The file operations and their progress (`OpCenter`).
    pub(crate) const OPS: Self = Self(1 << 7);
    /// What Undo and Redo would do (`UndoHistory`, `RedoStack`).
    pub(crate) const UNDO: Self = Self(1 << 8);
    /// The items cut to the clipboard, drawn faded (`CutMarks`).
    pub(crate) const CUT: Self = Self(1 << 9);
    /// The update found, and its download in the background (`UpdateState`, `update_quiet`).
    pub(crate) const UPDATE: Self = Self(1 << 10);
    /// Why the global shortcut isn't registered (`global_hotkey`).
    pub(crate) const HOTKEY: Self = Self(1 << 11);
    /// The problem report as it will be sent, and the result of sending it (`report_page`).
    pub(crate) const REPORT: Self = Self(1 << 12);
    /// Whether programs run as administrator reach this Arke, for Settings (`machine_class`,
    /// #451).
    pub(crate) const ADMIN_PROGRAMS: Self = Self(1 << 13);
    /// Folder sizes shown that went out of date (`SizesOutdated`, #1349).
    pub(crate) const SIZES: Self = Self(1 << 14);
    /// Whether the Recycle Bin holds anything (`BinHeld`, #2213).
    pub(crate) const BIN: Self = Self(1 << 15);
    /// What kind of drive each is, its own icon and whether it is locked (`DriveLooks`, #2421).
    pub(crate) const DRIVES: Self = Self(1 << 16);

    /// What has which tags, and the tag being put on items (`TagStore`, #312).
    pub(crate) const TAGS: Self = Self(1 << 17);

    const fn has(self, part: Self) -> bool {
        self.0 & part.0 == part.0
    }
}

impl std::ops::BitOr for Stores {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Redraws the view of `cx` whenever one of `stores` changes. Call once, in the view's
/// constructor, and keep what it returns for as long as the view lives.
pub(crate) fn follow<V: 'static>(stores: Stores, cx: &mut Context<V>) -> Vec<Subscription> {
    let mut watch = Vec::new();
    if stores.has(Stores::SETTINGS) {
        // Read only: the settings exist before any view (memory-only in tests), and one made here
        // would be replaced by the app's own, leaving this one followed.
        if let Some(settings) = crate::settings::SettingsStore::try_global(cx) {
            watch.push(cx.observe(&settings, |_, _, cx| cx.notify()));
        }
    }
    if stores.has(Stores::PREFS) {
        watch.push(cx.observe_global::<crate::prefs::Revision>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::SHELF) {
        let shelf = crate::shelf::ShelfStore::global(cx);
        watch.push(cx.observe(&shelf, |_, _, cx| cx.notify()));
    }
    if stores.has(Stores::WORKSPACES) {
        let saved = crate::saved_workspaces::WorkspaceStore::global(cx);
        watch.push(cx.observe(&saved, |_, _, cx| cx.notify()));
    }
    if stores.has(Stores::TAGS) {
        let tags = crate::tags::TagStore::global(cx);
        watch.push(cx.observe(&tags, |_, _, cx| cx.notify()));
    }
    if stores.has(Stores::FOLDER_VIEWS) {
        let views = crate::folder_views::FolderViewStore::global(cx);
        watch.push(cx.observe(&views, |_, _, cx| cx.notify()));
    }
    if stores.has(Stores::SEARCH_HISTORY) {
        let history = crate::search_history::SearchHistory::global(cx);
        watch.push(cx.observe(&history, |_, _, cx| cx.notify()));
    }
    if stores.has(Stores::GLOBAL_SEARCH) {
        // Made at startup, before any window (`lib.rs`); without it (a benchmark, most tests)
        // there is no index to draw.
        if let Some(search) = crate::global_search::GlobalSearch::global(cx) {
            watch.push(cx.observe(&search, |_, _, cx| cx.notify()));
        }
    }
    if stores.has(Stores::OPS) {
        watch.push(cx.observe_global::<crate::op_center::OpCenter>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::UNDO) {
        watch.push(cx.observe_global::<crate::explorer::UndoHistory>(|_, cx| cx.notify()));
        watch.push(cx.observe_global::<crate::explorer::RedoStack>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::CUT) {
        watch.push(cx.observe_global::<crate::explorer::ops::CutMarks>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::SIZES) {
        watch.push(cx.observe_global::<crate::explorer::sizes::SizesOutdated>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::BIN) {
        watch.push(cx.observe_global::<crate::recycle_bin::BinHeld>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::DRIVES) {
        watch.push(cx.observe_global::<crate::drive_looks::DriveLooks>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::UPDATE) {
        watch.push(cx.observe_global::<crate::update::UpdateState>(|_, cx| cx.notify()));
        watch.push(cx.observe_global::<crate::update_quiet::Quiet>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::HOTKEY) {
        watch.push(cx.observe_global::<crate::global_hotkey::State>(|_, cx| cx.notify()));
    }
    if stores.has(Stores::REPORT) {
        watch.push(cx.observe_global::<crate::workspace::ReportDraft>(|_, cx| cx.notify()));
        watch.push(cx.observe_global::<crate::workspace::ReportNote>(|_, cx| cx.notify()));
    }
    #[cfg(windows)]
    if stores.has(Stores::ADMIN_PROGRAMS) {
        watch.push(crate::platform::takeover::observe_admin_programs(cx));
    }
    watch
}

/// Notes that the view `id` is drawing (call first thing in its `render`); tests count it.
#[inline]
pub(crate) fn drawing(id: gpui::EntityId) {
    #[cfg(test)]
    RENDERS.with_borrow_mut(|renders| *renders.entry(id).or_default() += 1);
    #[cfg(not(test))]
    let _ = id;
}

#[cfg(test)]
thread_local! {
    /// How many times each view drew, in this test's thread.
    static RENDERS: std::cell::RefCell<std::collections::HashMap<gpui::EntityId, usize>> =
        std::cell::RefCell::default();
}

/// Tests: how many times the view `id` drew so far (see [`drawing`]).
#[cfg(test)]
pub(crate) fn renders(id: gpui::EntityId) -> usize {
    RENDERS.with_borrow(|renders| renders.get(&id).copied().unwrap_or(0))
}
