// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The folder a window is asked to open on is listed while the window is still being made
//! ([`ListAhead`]), with the options its pane will ask for. [`begin`] does so for a request that
//! reaches a running Arke, [`ColdStart`] at a start, before there is an app. The first pane on that
//! folder takes the listing over ([`take`]); one that nobody took ends with [`end`].
//!
//! Only for folders on this PC: a share, a server or a place in an archive is listed once its pane
//! asks, as before.

use std::path::Path;
use std::sync::Arc;

use arke_core::{ListAhead, RealFs};
use gpui::{App, Context, Global};
use parking_lot::Mutex;

use super::folder_view::opening_options;
use super::{Explorer, Services, spawn_thread};
use crate::folder_views::{self, FolderViewStore};
use crate::settings::{self, Settings, SettingsStore};

/// The listing started for the window being opened, until its pane takes it.
struct OpeningList(Option<ListAhead>);

impl Global for OpeningList {}

/// Whether `path` is one to list ahead. String handling only. With `ARKE_OLD_LISTING` none is.
fn on_this_pc(path: &Path) -> bool {
    !arke_core::site::off_disk(path)
        && !arke_core::path::is_unc(path)
        && !arke_core::fs::old_listing()
}

/// Dotfiles and protected system files are hidden as `settings` say. A pane sets this when the
/// settings change, so the first listing of a start went by the defaults.
fn apply_hidden_rules(settings: &Settings) {
    arke_core::entry::set_hidden_rules(settings.hide_dotfiles, settings.show_protected);
}

/// A window is about to open on `path`: starts listing it, unless that is under way already.
pub(crate) fn begin(path: &Path, services: &Services, cx: &mut App) {
    let under_way = cx
        .try_global::<OpeningList>()
        .and_then(|opening| opening.0.as_ref())
        .is_some_and(|ahead| ahead.is_of(path));
    if under_way || !on_this_pc(path) {
        return;
    }
    let resolved = FolderViewStore::global(cx).update(cx, |views, _| views.resolve(path));
    let store = SettingsStore::global(cx);
    let settings = &store.read(cx).settings;
    apply_hidden_rules(settings);
    let opts = opening_options(settings, resolved, services.shell.as_ref());
    let ahead = ListAhead::start(
        Arc::clone(&services.fs),
        services.shell.net_probe(),
        path.to_path_buf(),
        opts,
    );
    cx.set_global(OpeningList(Some(ahead)));
}

/// The listing started for a window on `path`, for its pane.
pub(super) fn take(path: &Path, cx: &mut App) -> Option<ListAhead> {
    if !cx.has_global::<OpeningList>() {
        return None;
    }
    cx.global_mut::<OpeningList>()
        .0
        .take_if(|ahead| ahead.is_of(path))
}

/// The window is open, or couldn't be: a listing no pane took ends.
pub(crate) fn end(cx: &mut App) {
    if cx.has_global::<OpeningList>() {
        cx.global_mut::<OpeningList>().0 = None;
    }
}

/// Tests: whether the folder being listed ahead is listed in full.
#[cfg(test)]
pub(crate) fn listed(cx: &App) -> bool {
    cx.try_global::<OpeningList>()
        .and_then(|opening| opening.0.as_ref())
        .is_some_and(ListAhead::is_listed)
}

/// The folder Arke was started with, listed while the graphics device is made and the app set up.
/// A thread reads the settings and the remembered views it needs for that itself.
pub(crate) struct ColdStart(Arc<Mutex<Slot>>);

#[derive(Default)]
struct Slot {
    ahead: Option<ListAhead>,
    /// The app is about to open its window: too late to start.
    closed: bool,
}

impl ColdStart {
    /// Call once this process is the one that opens the window.
    pub(crate) fn begin(path: &Path) -> Option<Self> {
        if !on_this_pc(path) {
            return None;
        }
        let path = path.to_path_buf();
        let state = Arc::new(Mutex::new(Slot::default()));
        let slot = Arc::clone(&state);
        spawn_thread("list-ahead", move || {
            use arke_core::net::NetProbe as _;
            // A mapped drive is a share too.
            let probe = crate::platform::sys::SystemNetProbe;
            if probe.unc(&path).is_some() {
                return;
            }
            let settings = settings::default_path()
                .and_then(|file| settings::load(&file))
                .unwrap_or_default();
            let resolved = folder_views::default_path()
                .filter(|_| settings.remember_folder_views)
                .and_then(|file| folder_views::peek_file(&file).resolve(&path));
            let opts = opening_options(&settings, resolved, &crate::platform::SystemShell);
            let mut slot = slot.lock();
            if slot.closed {
                return;
            }
            // Before the app has a pane, which would list its folder again once they changed.
            apply_hidden_rules(&settings);
            slot.ahead = Some(ListAhead::start(
                Arc::new(RealFs),
                Some(Arc::new(probe)),
                path,
                opts,
            ));
        });
        Some(Self(state))
    }

    /// The window is about to open: its pane finds the listing, if it has started.
    pub(crate) fn hand_to(&self, cx: &mut App) {
        let ahead = {
            let mut slot = self.0.lock();
            slot.closed = true;
            slot.ahead.take()
        };
        cx.set_global(OpeningList(ahead));
    }
}

impl Explorer {
    /// Takes in what the listing started ahead has found so far, as if it came just now; the rest
    /// comes as usual. Called as the pane starts handling events, after the window's first frame.
    pub(super) fn take_ahead(&mut self, cx: &mut Context<Self>) {
        for event in self.dir_service.take_ahead() {
            self.handle_io(event, cx);
        }
    }

    /// Before the window's first frame: if the whole folder is listed by now, that frame has the
    /// list. Anything else (a folder still being read, one that is gone, a file) goes on after
    /// it, as ever.
    pub(crate) fn list_in_first_frame(&mut self, cx: &mut Context<Self>) {
        if self.dir_service.listed_ahead() {
            self.take_ahead(cx);
        }
    }
}
