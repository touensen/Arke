// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A new host warms up before it is asked anything: it reads one menu of each of a few kinds of
//! items ([`Learned::recent`](super::learned::Learned::recent)), so their extensions are loaded and
//! "Send to" has built its list. It runs at the priority the host was started with.
//!
//! What the menus had goes to Arke ([`Reply::Warmed`]), so a kind of item that was never
//! right-clicked has its other programs' items from the first time on, and Settings can show them
//! (#2394).
//!
//! An extension may take seconds, or never come back: one for folders once held a host up for a
//! quarter of an hour. So a menu that takes long is left to go on by itself, on the thread it is
//! read on, and the next one starts; and a request that comes in meanwhile is served at once, on
//! another thread, whatever the warm-up is on.

use std::path::Path;
use std::time::Instant;

use super::{
    HostReply, HostRequest, Reply, STUCK_AFTER, StandIn, WARM_HUNG, WARM_REPLY, WARM_WAIT,
    WARMED_REPLY, WARMING_REPLY, Warmer, spare,
};
use crate::platform::context_menu;
use crate::shell::{PlatformError, ShellMenu};

type Read = flume::Receiver<Result<ShellMenu, PlatformError>>;

/// A menu of the warm-up still being read as it went on.
struct Left {
    /// Its place in [`HostRequest::Warm`].
    at: usize,
    /// Kept until it is read.
    item: StandIn,
    read: Read,
    since: Instant,
}

/// What ended the wait for a menu.
enum Came {
    Menu(Option<ShellMenu>),
    /// Arke asks for something.
    Asked(HostRequest),
    /// Arke closed the host.
    Closed,
}

/// A spare warms up ([`warm_up`]), says it has ([`WARM_REPLY`]) and gives its memory back;
/// returns a request that came meanwhile, to serve first.
pub(super) fn warm_and_say_so(
    rx: &flume::Receiver<HostRequest>,
    send_reply: &(impl Fn(&HostReply) + Clone + Send + 'static),
) -> Option<HostRequest> {
    let mut left = Vec::new();
    let first = warm_up(rx, send_reply, &mut left);
    watch_left(left, send_reply.clone());
    send_reply(&HostReply {
        id: WARM_REPLY,
        result: Ok(Reply::Warm),
    });
    spare::give_memory_back();
    first
}

/// Reads the menus a spare is told ([`HostRequest::Warm`]: the kinds of items last right-clicked,
/// #726); arke.exe's when it is told none. A host started for a menu is asked for it at once and
/// doesn't warm up: that menu loads what it needs. A request that comes in meanwhile ends the
/// warm-up, and is returned to be served first when it was taken off the queue. The menus that
/// weren't waited for go to `left`.
fn warm_up(
    rx: &flume::Receiver<HostRequest>,
    send_reply: &impl Fn(&HostReply),
    left: &mut Vec<Left>,
) -> Option<HostRequest> {
    let mut menus = match rx.recv_timeout(WARM_WAIT) {
        Ok(HostRequest::Warm { menus }) => menus,
        Ok(asked) => return Some(asked),
        Err(flume::RecvTimeoutError::Timeout) => Vec::new(),
        Err(flume::RecvTimeoutError::Disconnected) => return None,
    };
    let exe = crate::paths::own_exe().ok()?;
    if menus.is_empty() {
        menus.push(Warmer {
            kind: ".exe".to_owned(),
            path: Some(exe.clone()),
        });
    }
    let dir = crate::paths::menu_warm_dir()?;
    for (at, warmer) in menus.iter().enumerate() {
        if !rx.is_empty() {
            return None;
        }
        let Some(item) = StandIn::of(warmer, &exe, &dir) else {
            continue;
        };
        send_reply(&HostReply {
            id: WARMING_REPLY,
            result: Ok(Reply::Warming(at)),
        });
        let since = Instant::now();
        let Ok(read) = context_menu::warm(&item.path, item.background) else {
            continue;
        };
        let came = flume::Selector::new()
            .recv(rx, |asked| asked.map_or(Came::Closed, Came::Asked))
            .recv(&read, |menu| Came::Menu(menu.ok().and_then(Result::ok)))
            .wait_timeout(STUCK_AFTER);
        let asked = match came {
            Ok(Came::Menu(menu)) => {
                if let Some(menu) = menu {
                    send_reply(&warmed(at, &item.path, menu));
                }
                continue;
            }
            Ok(Came::Closed) => return None,
            Ok(Came::Asked(request)) => Some(request),
            Err(_still_reading) => None,
        };
        context_menu::leave_warming();
        left.push(Left {
            at,
            item,
            read,
            since,
        });
        if asked.is_some() {
            return asked;
        }
    }
    // Empty now, unless an extension has a file in it open still.
    let _ = std::fs::remove_dir(&dir);
    if rx.is_empty() {
        // Send To, which Arke lists itself (#278).
        context_menu::warm_send_to(&exe);
    }
    None
}

fn warmed(at: usize, item: &Path, menu: ShellMenu) -> HostReply {
    HostReply {
        id: WARMED_REPLY,
        result: Ok(Reply::Warmed {
            at,
            item: item.to_path_buf(),
            menu,
        }),
    }
}

/// Waits for the menus of the warm-up that weren't waited for: each is told to Arke as it comes,
/// or as one that hangs once it took [`WARM_HUNG`].
fn watch_left(left: Vec<Left>, send_reply: impl Fn(&HostReply) + Send + 'static) {
    if left.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("shell-host-warm".into())
        .spawn(move || {
            for one in left {
                let patience = WARM_HUNG.saturating_sub(one.since.elapsed());
                match one.read.recv_timeout(patience) {
                    Ok(Ok(menu)) => send_reply(&warmed(one.at, &one.item.path, menu)),
                    Err(flume::RecvTimeoutError::Timeout) => send_reply(&HostReply {
                        id: WARMING_REPLY,
                        result: Ok(Reply::WarmHung(one.at)),
                    }),
                    Ok(Err(_)) | Err(flume::RecvTimeoutError::Disconnected) => {}
                }
            }
        });
}
