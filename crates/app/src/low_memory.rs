// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system's "memory is low" signal, on the UI thread.
//!
//! [`watch`] (called once at startup) listens through `arke_platform::memory` and, each time the
//! system runs short of memory, runs every subscriber on the UI thread. The first subscriber is
//! `droppable::drop_all`, the second [`release_minimized_surfaces`]. Anything else that can give
//! memory back when asked joins with [`subscribe`] and is called the same way: once per time
//! memory ran short, and again only after memory was plentiful in between, so a subscriber need
//! not guard against being called in a storm.
//!
//! A subscriber should free what it can rebuild and return quickly: the UI thread is waiting.

use std::rc::Rc;

use gpui::{App, Global};

type Subscriber = Rc<dyn Fn(&mut App)>;

/// Who is told when memory runs short.
#[derive(Default)]
struct Subscribers(Vec<Subscriber>);

impl Global for Subscribers {}

/// Calls `listener` on the UI thread each time the system runs short of memory.
pub(crate) fn subscribe(cx: &mut App, listener: impl Fn(&mut App) + 'static) {
    cx.default_global::<Subscribers>().0.push(Rc::new(listener));
}

/// Starts listening for the system's signal (once; later calls do nothing). Costs a thread that
/// sleeps until the signal comes.
pub(crate) fn watch(cx: &mut App) {
    if cx.has_global::<Watching>() {
        return;
    }
    cx.set_global(Watching);
    subscribe(cx, |cx| {
        crate::droppable::drop_all(cx, crate::droppable::Reason::MemoryShort);
    });
    subscribe(cx, release_minimized_surfaces);
    // One pending signal is as good as many: the subscribers run for all of them.
    let (tx, rx) = flume::bounded::<()>(1);
    arke_platform::memory::on_low_memory(move || {
        let _ = tx.try_send(());
    });
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            cx.update(run_subscribers);
        }
    })
    .detach();
}

/// Each of Arke's windows that is minimized now gives back the memory its picture on screen takes
/// (Windows: its swap chain, about 4 bytes per window pixel for each of its buffers, and its depth
/// buffer), which a minimized window doesn't draw into. Restoring it makes them again at its size
/// before its first frame, a frame drawn in full. Only when memory is short, never on minimizing:
/// a restore that has to make them again costs more than one that finds them.
///
/// Its thumbnails need nothing here: `droppable::drop_all`, called first, lets go of what each
/// minimized window's views pinned and of every decoded image no visible window shows, and takes
/// those images out of every window's GPU atlas (what a visible window shows stays: it would be
/// decoded again on its next frame). A minimized window draws no frame, so it pins nothing again
/// until it is restored, when the ones it shows are decoded again from the compressed copies (or
/// the disk cache).
fn release_minimized_surfaces(cx: &mut App) {
    // Behind the images `drop_all` takes out of the windows' atlases, which are deferred the same
    // way: the flush that gives a swap chain back then destroys their textures too, which nothing
    // else would do while every window is minimized and none presents.
    cx.defer(|cx| {
        let mut released = 0;
        for window in cx.windows() {
            let handle = window.update(cx, |_, window, _| crate::shell::window_ref(window));
            if let Ok(Some(handle)) = handle
                && crate::platform::sys::release_minimized_surface(handle)
            {
                released += 1;
            }
        }
        if released > 0 {
            log::info!("{released} minimized window(s) gave back their swap chains");
        }
    });
}

/// Marks that [`watch`] has started.
struct Watching;

impl Global for Watching {}

/// Calls every subscriber, as a signal from the system does.
pub(crate) fn run_subscribers(cx: &mut App) {
    log::info!("the system is short of memory");
    let all: Vec<Subscriber> = cx
        .default_global::<Subscribers>()
        .0
        .iter()
        .map(Rc::clone)
        .collect();
    for subscriber in all {
        subscriber(cx);
    }
}
