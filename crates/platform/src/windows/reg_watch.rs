// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Hears when something under `HKEY_CURRENT_USER` changes, from the registry itself: a thread that
//! sleeps until Windows says so, no timer. Read only.
//!
//! A key that doesn't exist can't be watched, so a watch is given the key it is about and the ones
//! it would appear below ([`Watched`]), and takes the first that is there each time.

use std::sync::Arc;

use arke_core::wide;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, WAIT_EVENT, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{Owned, PCWSTR};

/// A key under `HKEY_CURRENT_USER`, and whether what is below it counts too.
pub(super) type Watched = (String, bool);

/// An event a thread sleeps on, closed when the last share is dropped.
pub(super) struct Event(pub(super) Owned<HANDLE>);

// SAFETY: an event handle may be set, waited on and closed from any thread.
unsafe impl Send for Event {}
// SAFETY: as above; setting and waiting need no exclusive access.
unsafe impl Sync for Event {}

impl Event {
    /// A new unnamed event, not set; `manual` keeps it set until reset, otherwise a wait resets it.
    pub(super) fn new(manual: bool) -> Option<Arc<Self>> {
        // SAFETY: an unnamed event, not set; no pointers.
        let event = unsafe { CreateEventW(None, manual, false, PCWSTR::null()) }.ok()?;
        // SAFETY: CreateEventW returned a new handle that only this holds; closed when the
        // last share of the Arc goes.
        Some(Arc::new(Self(unsafe { Owned::new(event) })))
    }
}

/// A running watch; dropping it ends its thread.
pub(super) struct RegistryWatch {
    stop: Arc<Event>,
}

impl RegistryWatch {
    /// Starts watching the first of `keys` that exists, on a thread called `name`, which calls
    /// `changed` after each change. The state isn't read here, so the first read is up to the
    /// caller. `None` when the thread can't be started.
    pub(super) fn start(
        name: &str,
        keys: Vec<Watched>,
        changed: impl Fn() + Send + 'static,
    ) -> Option<Self> {
        let stop = Event::new(true)?;
        let event = Arc::clone(&stop);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || watch(&event, &keys, &changed))
            .ok()?;
        Some(Self { stop })
    }
}

impl Drop for RegistryWatch {
    fn drop(&mut self) {
        // SAFETY: the event lives as long as `self.stop`, which this holds.
        if let Err(err) = unsafe { SetEvent(*self.stop.0) } {
            // The thread stays asleep until the process ends; it holds nothing but the key.
            log::debug!("could not wake a registry watch to stop: {err}");
        }
    }
}

/// Opens the first of `keys` that exists, for notifications, and asks Windows to set `changed`
/// when it or what is below it (as the key says) changes. One notice per request: the caller asks
/// again after each. `None` when none exists or Windows refuses.
fn arm(keys: &[Watched], changed: &Event) -> Option<Owned<HKEY>> {
    for (path, subtree) in keys {
        let path = wide(path);
        let mut handle = HKEY::default();
        // SAFETY: the path is NUL-terminated and outlives the call; the out pointer is valid.
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                KEY_NOTIFY,
                &raw mut handle,
            )
        };
        if opened != ERROR_SUCCESS {
            continue;
        }
        // SAFETY: RegOpenKeyExW opened a new key that only this holds; Owned closes it once.
        let key = unsafe { Owned::new(handle) };
        // SAFETY: the key is open for notifications and the event outlives it (the caller keeps
        // both for the wait); asynchronous, so it returns at once.
        let asked = unsafe {
            RegNotifyChangeKeyValue(
                *key,
                *subtree,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                Some(*changed.0),
                true,
            )
        };
        if asked == ERROR_SUCCESS {
            return Some(key);
        }
    }
    None
}

/// The watch thread: calls `tell` each time the registry says something changed, and sleeps
/// otherwise.
fn watch(stop: &Event, keys: &[Watched], tell: &dyn Fn()) {
    let Some(changed) = Event::new(false) else {
        return;
    };
    let mut was_changed = false;
    loop {
        // Armed again before the change is told, so one after the read that follows is heard too.
        // The key is opened anew each time: one deleted and made again is not the key the last
        // request was for.
        let key = arm(keys, &changed);
        if was_changed {
            tell();
        }
        let handles = [*stop.0, *changed.0];
        let watched = if key.is_some() {
            &handles[..]
        } else {
            &handles[..1]
        };
        // SAFETY: both handles are events that the caller and this thread keep open.
        let woke = unsafe { WaitForMultipleObjects(watched, false, INFINITE) };
        if woke != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
            // Stopped, or the wait failed: either way nothing is left to wait for.
            return;
        }
        was_changed = true;
    }
}
