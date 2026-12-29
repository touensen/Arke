// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Open folders in Arke": Arke stands in for the system's file manager, so folders other
//! programs open (and their "Show in folder") show in Arke.
//!
//! What shared code needs of it: [`OpenRequest`], a folder the system's file manager would have
//! shown, and the entry points main.rs starts, follows the setting with and stops. On Windows
//! (`platform/windows/`) these are the folder handler registration (`folder_handler.rs`), the COM
//! class the folder verbs call (`folder_com.rs`), a watcher that takes over File Explorer's new
//! windows (`takeover.rs`), a Win+E hook (`e_hook.rs`) and a stand-in shell window that collects
//! what a "Show in folder" caller selects (`openinfolder.rs`).

pub(crate) use arke_platform::takeover::OpenRequest;

// The watcher for the system file manager's new windows; requests arrive on its channel.
#[cfg(not(windows))]
pub(crate) use super::port::takeover::Watcher;
#[cfg(windows)]
pub(crate) use super::windows::takeover::Watcher;

/// What the system's file manager icon does here, read when Settings opens (one registry read,
/// never polled): whether it skips the registration, as the key does ([`key_skips_handler`]).
pub(crate) fn icon_skips_handler(cx: &gpui::App) -> bool {
    #[cfg(test)]
    if let Some(forced) = cx.try_global::<DirectLaunchForTest>() {
        return forced.0;
    }
    let _ = cx;
    key_skips_handler()
}

/// Tests: what [`icon_skips_handler`] answers, whatever this PC does.
#[cfg(test)]
pub(crate) struct DirectLaunchForTest(pub(crate) bool);

#[cfg(test)]
impl gpui::Global for DirectLaunchForTest {}

// The system's "open the file manager" key, where it skips the registration (Windows: Win+E
// with File Explorer's direct launch): a hook that takes it, whether it is needed and what that
// was read from (for the log), and whether the key is to open Arke at all (so the platform logs
// a miss even with no hook running).
#[cfg(not(windows))]
pub(crate) use super::port::takeover::{
    DirectLaunchWatch, KeyHook, key_skips_handler, key_skips_handler_details, set_key_wanted,
};
#[cfg(windows)]
pub(crate) use super::windows::e_hook::{
    DirectLaunchWatch, Hook as KeyHook, direct_launch_active as key_skips_handler,
    direct_launch_details as key_skips_handler_details, set_wanted as set_key_wanted,
};

// The system calling the resident Arke to open folders (Windows: the folder verbs' COM class):
// answering while resident, passing calls on when started for them while another Arke is
// resident, and the argument the system starts Arke with for that.
#[cfg(not(windows))]
pub(crate) use super::port::takeover::{forward_until_idle, is_server_start_arg, serve};
#[cfg(windows)]
pub(crate) use super::windows::folder_com::{
    forward_until_idle, is_embedding_arg as is_server_start_arg, serve,
};

// "Show in folder" while Arke is the folder handler: what the caller selects, collected for the
// running Arke.
#[cfg(not(windows))]
pub(crate) use super::port::takeover::{ShowInFolder, catch_show_in_folder};
#[cfg(windows)]
pub(crate) use super::windows::openinfolder::{
    Linger as ShowInFolder, start as catch_show_in_folder,
};

// Programs running as administrator, which the per-user registration doesn't reach (Windows: Arke's
// COM class registered machine-wide with administrator approval, #451): what Settings shows about
// it, and asking for approval again.
#[cfg(not(windows))]
pub(crate) use super::port::takeover::{admin_programs_status, fix_admin_programs};
#[cfg(all(windows, test))]
pub(crate) use super::windows::machine_class::{
    Job as AdminProgramsJob, Status as AdminProgramsStatus,
    set_for_test as set_admin_programs_for_test,
};
#[cfg(windows)]
pub(crate) use super::windows::machine_class::{
    fix as fix_admin_programs, status as admin_programs_status,
};

/// Redraws the view of `cx` when what Settings shows about programs run as administrator changes
/// (`redraw::follow`).
#[cfg(windows)]
pub(crate) fn observe_admin_programs<V: 'static>(cx: &mut gpui::Context<V>) -> gpui::Subscription {
    cx.observe_global::<super::windows::machine_class::State>(|_, cx| cx.notify())
}

// The registration that makes Arke the file manager: whether this process may touch it, keeping
// it in step with the setting, `--restore-explorer`, and what it is now (for a bug report).
#[cfg(not(windows))]
pub(crate) use super::port::takeover::{
    describe_registration, follow_registration, registration_allowed, restore_cli,
};
#[cfg(windows)]
pub(crate) use super::windows::folder_handler::{
    describe as describe_registration, follow_registration, give_back_for_missing,
    give_back_on_quit, restore_cli, shell_allowed as registration_allowed,
};
/// Arke is quitting: elsewhere the registration names no program by its path, so nothing is
/// given back.
#[cfg(not(windows))]
pub(crate) const fn give_back_on_quit(
    _reason: Option<crate::update_quiet::QuitReason>,
    _cx: &gpui::App,
) {
}
/// The installer left this program under another name (#3043): elsewhere it never does.
#[cfg(not(windows))]
pub(crate) const fn take_name_back() {}
#[cfg(windows)]
pub(crate) use super::windows::exe_follow::take_name_back;
/// The program folders open in is gone for good (an update lost it, #2169): elsewhere nothing
/// opens folders through a registered program to give back.
#[cfg(not(windows))]
pub(crate) const fn give_back_for_missing(_exe: &std::path::Path) {}
