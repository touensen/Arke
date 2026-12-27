// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What Windows offers for a program that wants to hold less memory: its signal that the system is
//! short of it, and a way to hand the heap's free pages back. The neutral part is
//! `crate::memory`.

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    CreateMemoryResourceNotification, HeapOptimizeResources, HeapSetInformation,
    HighMemoryResourceNotification, LowMemoryResourceNotification,
};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::core::Owned;

/// `HEAP_OPTIMIZE_RESOURCES_INFORMATION`: the argument of `HeapOptimizeResources`.
#[repr(C)]
struct HeapOptimizeResourcesInformation {
    version: u32,
    flags: u32,
}

/// `HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION`, the only version there is.
const HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION: u32 = 1;

/// Waits on the system's low-memory object and calls `on_low` each time memory runs short, on the
/// calling thread, which it never returns from.
///
/// The low object stays signalled for as long as memory is short, so waiting on it again at once
/// would call `on_low` over and over while nothing could have been given back in between. After
/// each call it waits for the system's high-memory object instead (memory is plentiful again)
/// and only then arms the low one again. Both waits are for the system's signal: nothing is polled.
pub(crate) fn run_low_memory_watch(on_low: impl Fn()) {
    // SAFETY: a plain Win32 call; the handle is closed when its owner drops.
    let low = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) };
    // SAFETY: as above.
    let high = unsafe { CreateMemoryResourceNotification(HighMemoryResourceNotification) };
    let (Ok(low), Ok(high)) = (low, high) else {
        log::debug!("the system's memory notifications are not available");
        return;
    };
    // SAFETY: the handle was just created and nothing else closes it.
    let low = unsafe { Owned::new(low) };
    // SAFETY: as above.
    let high = unsafe { Owned::new(high) };
    loop {
        if !wait(*low) {
            return;
        }
        on_low();
        if !wait(*high) {
            return;
        }
    }
}

/// Whether `handle` was signalled (false when the wait failed, which ends the watch).
fn wait(handle: HANDLE) -> bool {
    // SAFETY: `handle` is a notification object the caller keeps open.
    let result = unsafe { WaitForSingleObject(handle, INFINITE) };
    if result == WAIT_OBJECT_0 {
        return true;
    }
    log::debug!("waiting for a memory notification failed: {result:?}");
    false
}

/// Asks the system heap to return the free pages it holds (`HeapOptimizeResources` on every heap
/// of the process). Only memory nothing uses is given back: later allocations map pages again.
pub(crate) fn release_heap_pages() {
    let information = HeapOptimizeResourcesInformation {
        version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
        flags: 0,
    };
    // SAFETY: no heap handle means every heap of this process; the structure is the one this
    // information class takes, passed with its size.
    let result = unsafe {
        HeapSetInformation(
            None,
            HeapOptimizeResources,
            Some((&raw const information).cast()),
            size_of::<HeapOptimizeResourcesInformation>(),
        )
    };
    if let Err(err) = result {
        log::debug!("could not give heap pages back: {err}");
    }
}
