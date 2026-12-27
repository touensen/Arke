// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A tab's side of the per-folder view memory (`folder_views.rs`).
//!
//! Rules, with "Remember view for each folder" on:
//! - Opening a folder (new tab, back/forward, path bar, sidebar, double-click) shows it as it was
//!   left: view, icon size, sort, grouping (#478), where folders go (#309) and the Details columns
//!   (#732, #1020). Refreshing changes nothing.
//! - A folder never set shows the Settings defaults, and follows them when they change, unless a
//!   folder above it has "Also apply to subfolders" checked (the Sort flyout, #2078, #2116): then it
//!   takes all of these from the nearest one that has.
//! - Picking a view, sort, grouping, folder order or columns records it for the folder shown, with
//!   the rest as it is shown. Leaving a folder records nothing.
//! - Checking the box records the folder as it is shown, so the ones inside get what is on
//!   screen. Unchecked again, the folder keeps its view and the ones inside go back to the defaults.
//! - Search results neither record nor apply: they aren't a folder.
//! - Columns view is a way of browsing: moving to the parent, a subfolder, a sibling or a folder in
//!   a level above that was on screen (what the columns themselves do) keeps the columns and the
//!   sort instead of switching per folder.
//! - Downloads, with no view remembered for it, opens by Date modified, newest first, as in File
//!   Explorer (found by its known folder, not its name). A view the user picked there, or in a
//!   folder above it for its subfolders, always wins.
//! - A folder with no view remembered for it that would open in Details opens in Icons when its
//!   listing is mostly pictures and videos (#916), as File Explorer's Pictures and Videos folders
//!   do. Decided once, from the listing that came anyway; a view picked there, or in a folder
//!   above it for its subfolders, wins.
//! - New defaults in Settings reach tabs showing a folder without a remembered view; remembered
//!   folders keep theirs. "Reset folder views" puts tabs showing a remembered view back on the
//!   defaults.
//!
//! With it off, a tab keeps its own view, sort, grouping and folder order and follows the defaults
//! until changed, as before; nothing is recorded or applied, and the columns are the app-wide ones.

use std::path::Path;

use arke_core::{ListOptions, NavKind, SortColumn, SortSpec};
use gpui::{App, Context, Entity};

use super::groups::Grouping;
use super::{Explorer, IconSize, ViewMode};
use crate::folder_views::{FolderView, FolderViewStore, Picked, folder_key};
use crate::prefs::FolderColumns;
use crate::settings::{FolderOrder, Settings};
use crate::shell::{KnownFolder, PlaceKind, Shell};

/// What a tab showed before a navigation applied the target's view, to put back if the target
/// can't be opened.
#[derive(Clone, Copy, Debug)]
struct Before {
    sort: SortSpec,
    view: ViewMode,
    icons: IconSize,
    applied: bool,
    downloads: bool,
    media: bool,
    picked: Picked,
    own: Picked,
}

/// Per-folder view bookkeeping carried by a navigation that hasn't finished yet.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PendingView {
    before: Option<Before>,
    /// The user picked a view or sort while the folder was opening: save it once it opens.
    record: bool,
}

/// How a tab treats new defaults from Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DefaultsPolicy {
    /// Memory off: follow only where the tab still shows the old defaults (the user didn't pick).
    FollowUnchanged,
    /// The folder has no remembered view, so it shows the defaults, whatever they become.
    Follow,
    /// The folder's own remembered view stays.
    Keep,
    /// The folder shows its own default sort (Downloads): the view follows, the sort stays.
    KeepSort,
    /// The folder shows in icons for its pictures and videos (#916): the sort follows, the view
    /// stays.
    KeepView,
}

/// A tab's state for the per-folder memory, and the Settings defaults it last saw. Only this
/// module reads or changes it; settings changes hand it the new defaults.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about where the current view came from"
)]
pub(super) struct State {
    /// The setting is on (and this isn't a benchmark, which must not be steered by saved views)
    enabled: bool,
    /// The current sort and view came from, or were saved to, the memory for this folder (or a
    /// folder above it)
    applied: bool,
    /// The current sort is the Downloads default (newest first): nothing remembered or picked
    downloads: bool,
    /// The folder shows in icons because it is mostly pictures and videos (#916)
    media: bool,
    /// The listing of the folder being opened is still to say whether it is mostly pictures and
    /// videos: nothing of its own was remembered and it would open in Details
    media_check: bool,
    /// `FolderViewStore::resets` last seen
    resets: u64,
    /// The memory had finished loading when last seen
    loaded: bool,
    /// Last seen default sort, view and icon size. Tabs still on the old defaults follow when
    /// settings change.
    defaults: Defaults,
    /// Grouping, folder order and columns the tab shows, its folder's or from a folder above it;
    /// with the memory off, what the tab picked. `None` follows the settings.
    picked: Picked,
    /// The ones that are the folder's: what recording it keeps. Others than `picked` while the
    /// Columns view carries the tab's own through folders.
    own: Picked,
}

/// The Settings defaults of a folder's view: sort, view, and the size icons come in.
pub(super) type Defaults = (SortSpec, ViewMode, IconSize);

impl State {
    pub(super) const fn new(enabled: bool, store: &FolderViewStore, defaults: Defaults) -> Self {
        Self {
            enabled,
            applied: false,
            downloads: false,
            media: false,
            media_check: false,
            resets: store.resets(),
            loaded: store.loaded(),
            defaults,
            picked: Picked {
                group: None,
                folders: None,
                columns: None,
            },
            own: Picked {
                group: None,
                folders: None,
                columns: None,
            },
        }
    }

    /// Takes the Settings defaults `defaults`; returns the ones seen before when they differ.
    pub(super) fn new_defaults(&mut self, defaults: Defaults) -> Option<Defaults> {
        (defaults != self.defaults).then(|| std::mem::replace(&mut self.defaults, defaults))
    }

    /// How the folder shown is grouped: as it picked, or as the default in Settings (`default`)
    /// says.
    pub(super) fn grouping(&self, default: Grouping) -> Grouping {
        self.picked.group.unwrap_or(default)
    }

    /// Where folders go follows the setting: the folder shown never picked its own.
    pub(super) const fn folders_follow_setting(&self) -> bool {
        self.picked.folders.is_none()
    }

    /// The Details columns of the folder shown, when it (or a folder above it) has its own.
    pub(super) const fn columns(&self) -> Option<&FolderColumns> {
        self.picked.columns.as_ref()
    }
}

/// The sort `view` gives, with folders placed as it says, or as in `default`, the settings' sort.
const fn spec_of(view: FolderView, default: SortSpec) -> SortSpec {
    let spec = SortSpec {
        column: view.column,
        ascending: view.ascending,
        mixed: default.mixed,
        always_first: default.always_first,
        then: view.then,
        sections: None,
        group: None,
    };
    match view.picked.folders {
        Some(order) => order.apply(spec),
        None => spec,
    }
}

/// The options a new pane lists the folder it opens on with, worked out before there is one
/// ([`arke_core::ListAhead`]): `resolved` is what is remembered for the folder
/// ([`FolderViewStore::resolve`]). Wrong here, the folder would be listed a second time, so it
/// goes by the same rules as [`Explorer::take_resolved`] and `Explorer::list_sort`.
pub(super) fn opening_options(
    settings: &Settings,
    resolved: Option<FolderView>,
    shell: &dyn Shell,
) -> ListOptions {
    let default = settings.default_sort();
    let resolved = resolved.filter(|_| settings.remember_folder_views);
    let (sort, view) = resolved.map_or((default, settings.default_view), |v| {
        (spec_of(v, default), v.view)
    });
    let grouping = resolved
        .and_then(|v| v.picked.group)
        .unwrap_or_else(|| settings.default_grouping());
    ListOptions {
        sort: super::sort_filter::grouped_sort(sort, view, grouping, shell),
        show_hidden: settings.show_hidden,
        watch: true,
        follow_shortcut: true,
    }
}

impl Explorer {
    /// A navigation to `path` is about to be sent: show the target's view, and return what the
    /// navigation needs to carry. Called before the listing is requested, because the listing is
    /// sorted with `self.sort`.
    pub(super) fn folder_view_on_navigate(
        &mut self,
        path: &Path,
        kind: NavKind,
        cx: &mut Context<Self>,
    ) -> PendingView {
        // The same target sent again (hidden files toggled while it was opening): keep what was
        // applied, and anything the user picked since.
        let target = folder_key(path);
        if let Some(pending) = self
            .pending
            .as_ref()
            .filter(|p| folder_key(&p.path) == target)
        {
            return pending.folder_view;
        }
        if kind == NavKind::Refresh {
            return PendingView::default();
        }
        // Still on the way somewhere else: what is on screen is what the earlier navigation saved
        let before = self
            .pending
            .as_ref()
            .and_then(|p| p.folder_view.before)
            .unwrap_or(Before {
                sort: self.sort,
                view: self.view_mode,
                icons: self.icons.size,
                applied: self.folder_view.applied,
                downloads: self.folder_view.downloads,
                media: self.folder_view.media,
                picked: self.folder_view.picked,
                own: self.folder_view.own,
            });
        self.apply_folder_view(path, cx);
        PendingView {
            before: Some(before),
            record: false,
        }
    }

    fn apply_folder_view(&mut self, target: &Path, cx: &mut Context<Self>) {
        if !self.folder_view.enabled {
            return;
        }
        let resolved = FolderViewStore::global(cx).update(cx, |s, _| s.resolve(target));
        if self.columns_move(target) {
            // The columns keep the tab's view, sort and grouping; the target's own is still what
            // recording it keeps.
            self.folder_view.own = resolved.map_or_default(|v| v.picked);
            self.folder_view.media_check = false;
            return;
        }
        let (sort, view, icons) = self.take_resolved(target, resolved);
        // Only the fields: the listing about to be requested comes sorted this way, and the folder
        // being left shouldn't be re-sorted for the moment it stays on screen.
        self.sort = sort;
        self.set_icon_size(icons);
        self.set_view_mode(view, cx);
    }

    /// Takes in how `target` is to be shown (`resolved`, `None` when nothing is remembered for it)
    /// and returns its sort, view and icon size.
    fn take_resolved(
        &mut self,
        target: &Path,
        resolved: Option<FolderView>,
    ) -> (SortSpec, ViewMode, IconSize) {
        let (sort, view, icons) = if let Some(v) = resolved {
            (
                spec_of(v, self.folder_view.defaults.0),
                v.view,
                // A size is the folder's own only when it was remembered showing icons or
                // pictures. In Details, List or Columns it is whatever size the tab had, so icons
                // or pictures picked there later start at the default in Settings (#1737).
                if matches!(v.view, ViewMode::Icons | ViewMode::Photos) {
                    v.icons
                } else {
                    self.folder_view.defaults.2
                },
            )
        } else {
            let (sort, view) = self.unremembered_view(target);
            (sort, view, self.folder_view.defaults.2)
        };
        let downloads = resolved.is_none() && self.is_downloads(target);
        let picked = resolved.map_or_default(|v| v.picked);
        let state = &mut self.folder_view;
        state.applied = resolved.is_some();
        state.downloads = downloads;
        state.media = false;
        state.media_check = resolved.is_none() && view == ViewMode::Details;
        state.picked = picked;
        state.own = picked;
        (sort, view, icons)
    }

    /// Whether `path` is the Downloads known folder (from the places loaded off the UI thread; none
    /// until they arrive).
    fn is_downloads(&self, path: &Path) -> bool {
        let key = folder_key(path);
        self.places.iter().any(|p| {
            matches!(p.kind, PlaceKind::Folder(KnownFolder::Downloads))
                && folder_key(&p.path) == key
        })
    }

    /// The sort and view of a folder with no remembered view: the Settings defaults, except
    /// Downloads, which is newest first like in File Explorer.
    fn unremembered_view(&self, path: &Path) -> (SortSpec, ViewMode) {
        let (sort, view, _) = self.folder_view.defaults;
        if self.is_downloads(path) {
            return (
                SortSpec::by(SortColumn::Modified, false, sort.mixed)
                    .with_always_first(sort.always_first),
                view,
            );
        }
        (sort, view)
    }

    /// Columns view moving the way the columns do (to the parent, a subfolder, a folder next to
    /// this one in the parent column, or another drive from a drive root). Switching views on
    /// every such step would throw the user out of the columns, so these keep the tab's view and
    /// sort.
    fn columns_move(&self, target: &Path) -> bool {
        if self.view_mode != ViewMode::Columns {
            return false;
        }
        let Some(here) = self.display_path() else {
            return false;
        };
        let parent_key = |p: &Path| p.parent().map(folder_key);
        let (here_key, target_key) = (folder_key(here), folder_key(target));
        let (here_parent, target_parent) = (parent_key(here), parent_key(target));
        target_parent.as_ref() == Some(&here_key)
            || here_parent.as_ref() == Some(&target_key)
            || (target_parent.is_some() && target_parent == here_parent)
            // From one drive to another in the parent column's drives (#523).
            || (super::columns::is_drive_root(here) && super::columns::is_drive_root(target))
            // A click in a level above (#247).
            || self.browsing_columns()
    }

    /// The navigation opened its folder.
    pub(super) fn folder_view_on_commit(&mut self, pending: PendingView, cx: &mut Context<Self>) {
        if pending.record {
            self.remember_folder_view(cx);
        }
    }

    /// The navigation failed and the tab stays where it was: put that folder's view back.
    pub(super) fn folder_view_on_fail(&mut self, pending: PendingView, cx: &mut Context<Self>) {
        if let Some(before) = pending.before {
            let state = &mut self.folder_view;
            state.applied = before.applied;
            state.downloads = before.downloads;
            state.media = before.media;
            state.media_check = false;
            state.picked = before.picked;
            state.own = before.own;
            self.sort = before.sort;
            self.set_icon_size(before.icons);
            self.set_view_mode(before.view, cx);
            self.ensure_sorted(cx);
        }
    }

    /// The listing of the folder shown is complete: one opened with nothing remembered for it,
    /// that would show in Details, shows in Icons when it is mostly pictures and videos (#916).
    /// Decided once per opening, from the listing already in hand.
    pub(super) fn folder_view_on_listed(&mut self, cx: &mut Context<Self>) {
        if !self.folder_view.media_check || self.pending.is_some() {
            return;
        }
        let Some(model) = self.model.as_ref().filter(|m| m.complete) else {
            return;
        };
        self.folder_view.media_check = false;
        if !self.folder_view.enabled
            || self.search.mode
            || self.view_mode != ViewMode::Details
            || !arke_core::filetype::mostly_media(&model.entries)
        {
            return;
        }
        self.folder_view.media = true;
        self.set_view_mode(ViewMode::Icons, cx);
    }

    /// The user picked a view or sort: remember it for the folder shown.
    pub(super) fn remember_folder_view(&mut self, cx: &mut Context<Self>) {
        if !self.folder_view.enabled || self.search.mode {
            return;
        }
        // Picked while a folder is still opening: it's meant for that folder
        if let Some(pending) = self.pending.as_mut().filter(|p| p.kind != NavKind::Refresh) {
            pending.folder_view.record = true;
            return;
        }
        // Nothing opened (error page): nothing to remember it for
        let Some(path) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        self.folder_view.applied = true;
        self.folder_view.downloads = false;
        self.folder_view.media = false;
        self.folder_view.media_check = false;
        let view = FolderView {
            view: self.view_mode,
            icons: self.icons.size,
            column: self.sort.column,
            ascending: self.sort.ascending,
            then: self.sort.then,
            picked: self.folder_view.own,
        };
        FolderViewStore::global(cx).update(cx, |s, cx| s.record(&path, view, cx));
    }

    /// Whether "Also apply to subfolders" is checked for the folder shown (#2078, #2116). `None`
    /// where it has nothing to say: the memory is off, or this isn't a folder.
    pub(crate) fn for_subfolders(&self, cx: &App) -> Option<bool> {
        if !self.folder_view.enabled || self.search.mode {
            return None;
        }
        let path = self.current_path()?;
        Some(FolderViewStore::get(cx).is_some_and(|store| store.for_subfolders(path)))
    }

    /// Checks or unchecks it: the folder is remembered as it is shown, and with the box checked
    /// the folders inside it open the same way.
    pub(crate) fn toggle_for_subfolders(&mut self, cx: &mut Context<Self>) {
        let Some(on) = self.for_subfolders(cx) else {
            return;
        };
        // On the way to another folder: what is shown is that one's already, not this one's.
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.kind != NavKind::Refresh)
        {
            return;
        }
        let Some(path) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        self.remember_folder_view(cx);
        FolderViewStore::global(cx).update(cx, |s, cx| s.set_for_subfolders(&path, !on, cx));
        cx.notify();
    }

    /// How the folder shown is grouped (#402, #478).
    pub(crate) fn group_choice(&self) -> Grouping {
        self.folder_view.grouping(self.display.group)
    }

    /// The user picked how to group the folder shown: show it and remember it for the folder.
    pub(super) fn pick_grouping(&mut self, grouping: Grouping, cx: &mut Context<Self>) {
        if grouping == self.group_choice() {
            return;
        }
        self.folder_view.picked.group = Some(grouping);
        self.folder_view.own.group = Some(grouping);
        // Other groups: none of them is collapsed yet.
        self.reset_collapsed_groups();
        self.ensure_sorted(cx);
        cx.notify();
        self.remember_folder_view(cx);
    }

    /// The user picked where folders go in the folder shown (#309): show it and remember it.
    pub(super) fn pick_folder_order(&mut self, order: FolderOrder, cx: &mut Context<Self>) {
        self.folder_view.picked.folders = Some(order);
        self.folder_view.own.folders = Some(order);
        let sort = order.apply(self.sort);
        if sort == self.sort {
            // Already placed this way (by the settings): still the folder's own now.
            self.remember_folder_view(cx);
            return;
        }
        self.set_sort(sort, cx);
    }

    /// Where folders go in the folder shown.
    pub(super) const fn folder_order(&self) -> FolderOrder {
        FolderOrder::of(&self.sort)
    }

    /// The Details columns are about to change (#732, #1020): with the memory on, in a folder
    /// (not search results), they become the folder's own, started from what it shows now, and
    /// are returned to change. `None`: the app-wide columns change, as before.
    pub(super) fn own_columns_mut(&mut self) -> Option<&mut FolderColumns> {
        if !self.folder_view.enabled || self.search.mode || self.current_path().is_none() {
            return None;
        }
        Some(
            self.folder_view
                .picked
                .columns
                .get_or_insert_with(FolderColumns::current),
        )
    }

    /// The folder's own columns changed: remember them for the folder shown.
    pub(super) fn remember_columns(&mut self, cx: &mut Context<Self>) {
        if self.folder_view.picked.columns.is_none() {
            return;
        }
        self.folder_view.own.columns = self.folder_view.picked.columns;
        self.remember_folder_view(cx);
    }

    /// The Details columns of the folder shown when it has its own (search results never do).
    pub(super) fn folder_columns(&self) -> Option<&FolderColumns> {
        if self.search.mode {
            return None;
        }
        self.folder_view.columns()
    }

    /// Settings changed: follow the switch, and say how new defaults apply to this tab.
    pub(super) const fn folder_view_settings(&mut self, remember: bool) -> DefaultsPolicy {
        let enabled = remember && self.bench.is_none();
        if enabled != self.folder_view.enabled {
            self.folder_view.enabled = enabled;
            // Off: back to a view of the tab's own, nothing is "remembered" anymore
            self.folder_view.applied &= enabled;
            self.folder_view.downloads &= enabled;
            self.folder_view.media &= enabled;
            if !enabled {
                // The columns were the folder's; off, there are only the app-wide ones
                self.folder_view.picked.columns = None;
                self.folder_view.own = Picked {
                    group: None,
                    folders: None,
                    columns: None,
                };
            }
        }
        let state = &self.folder_view;
        match (state.enabled, state.applied) {
            (false, _) => DefaultsPolicy::FollowUnchanged,
            (true, false) if state.downloads && state.media => DefaultsPolicy::Keep,
            (true, false) if state.downloads => DefaultsPolicy::KeepSort,
            (true, false) if state.media => DefaultsPolicy::KeepView,
            (true, false) => DefaultsPolicy::Follow,
            (true, true) => DefaultsPolicy::Keep,
        }
    }

    /// The memory was reset or finished loading.
    pub(super) fn on_folder_views_changed(
        &mut self,
        store: Entity<FolderViewStore>,
        cx: &mut Context<Self>,
    ) {
        let (resets, loaded) = {
            let store = store.read(cx);
            (store.resets(), store.loaded())
        };
        if resets != self.folder_view.resets {
            self.folder_view.resets = resets;
            let picked = self.folder_view.picked != Picked::default();
            if self.folder_view.applied || (self.folder_view.enabled && picked) {
                self.folder_view.applied = false;
                self.folder_view.media = false;
                if self.folder_view.enabled {
                    self.folder_view.picked = Picked::default();
                    self.folder_view.own = Picked::default();
                }
                let here = self.display_path().map(Path::to_path_buf);
                let (sort, view) = here.as_deref().map_or(
                    (self.folder_view.defaults.0, self.folder_view.defaults.1),
                    |p| self.unremembered_view(p),
                );
                self.folder_view.downloads = here.as_deref().is_some_and(|p| self.is_downloads(p));
                self.show_view(sort, view, self.folder_view.defaults.2, cx);
            }
        }
        if loaded && !self.folder_view.loaded {
            self.folder_view.loaded = true;
            // The file arrived after this tab opened its folder: show it the way it was left,
            // unless the user already picked something here
            if self.folder_view.enabled
                && !self.folder_view.applied
                && !self.search.mode
                && let Some(path) = self.display_path().map(Path::to_path_buf)
            {
                if let Some(resolved) = store.update(cx, |s, _| s.resolve(&path)) {
                    let (sort, view, icons) = self.take_resolved(&path, Some(resolved));
                    self.show_view(sort, view, icons, cx);
                } else {
                    self.apply_downloads_default(cx);
                }
            }
        }
    }

    /// The places (and with them the Downloads folder) arrived, maybe after this tab opened its
    /// folder.
    pub(super) fn folder_view_on_places(&mut self, cx: &mut Context<Self>) {
        // Before the memory is loaded, its own arrival decides (a remembered view wins)
        if self.folder_view.loaded {
            self.apply_downloads_default(cx);
        }
    }

    /// The tab shows Downloads with nothing remembered for it and no sort picked: newest first.
    fn apply_downloads_default(&mut self, cx: &mut Context<Self>) {
        if !self.folder_view.enabled
            || self.folder_view.applied
            || self.folder_view.downloads
            || self.search.mode
            || self.view_mode == ViewMode::Columns
        {
            return;
        }
        let Some(path) = self.display_path().map(Path::to_path_buf) else {
            return;
        };
        // A sort other than the default was picked here already
        if self.sort != self.folder_view.defaults.0 || !self.is_downloads(&path) {
            return;
        }
        self.folder_view.downloads = true;
        let sort = self.unremembered_view(&path).0;
        self.apply_sort(sort, cx);
    }

    /// Switch the folder shown to `sort`, `view` and `icons` without recording anything. Grouping
    /// and columns may have changed with them: the list is sorted again if its order needs it.
    fn show_view(
        &mut self,
        sort: SortSpec,
        view: ViewMode,
        icons: IconSize,
        cx: &mut Context<Self>,
    ) {
        if sort == self.sort {
            self.ensure_sorted(cx);
        } else {
            self.apply_sort(sort, cx);
        }
        self.set_icon_size(icons);
        self.set_view_mode(view, cx);
        cx.notify();
    }
}

#[cfg(test)]
impl Explorer {
    /// The current sort and view come from the per-folder memory.
    pub(crate) fn folder_view_applied(&self) -> bool {
        self.folder_view.applied
    }
}
