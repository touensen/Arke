// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What each drive's icon shows beyond its being a drive: a disk on a cable, a stick or a disc
//! (#2421), the icon it was given in Windows (#1882), the lock of a BitLocker drive that is locked
//! now (#623), and the cross of a mapped drive that isn't connected (#1972) or whose server went
//! away (#3029).
//!
//! The drive list never waits for any of it: it is asked here, on a thread of its own after the
//! list is in ([`refresh`]), and only of the local drives, but for an icon set in the registry and
//! whether a mapped drive is connected, which Windows has on record. The answers are kept for the
//! icons to read while they draw; a drive found locked by failing to open, or opened after
//! unlocking, updates them too.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{AnyElement, App, Pixels, RenderImage, Window, img, prelude::*};
use parking_lot::RwLock;

pub(crate) use crate::platform::drive_look::DriveLook;
use crate::shell::{Place, PlaceKind, Shell};

/// The drives looked at.
static LOOKS: RwLock<Vec<Look>> = RwLock::new(Vec::new());

/// The sizes a drive's own icon is read at: those icon files are made in. It is drawn from the
/// next larger one.
const FRAMES: [u32; 7] = [16, 20, 24, 32, 48, 64, 128];

struct Look {
    root: PathBuf,
    kind: DriveLook,
    own: Option<OwnIcon>,
    locked: bool,
    /// A mapped drive Windows remembers but hasn't connected, or one out of reach.
    unconnected: bool,
}

/// The icon a drive was given, at [`FRAMES`].
struct OwnIcon {
    /// Tells one icon from another without comparing pictures.
    stamp: u64,
    frames: Vec<(u32, Arc<RenderImage>)>,
}

/// Counts up when a look changed: what the views that draw drives follow (`Stores::DRIVES`).
#[derive(Default)]
pub(crate) struct DriveLooks(u32);

impl gpui::Global for DriveLooks {}

/// The reads of [`refresh`].
#[derive(Default)]
struct Reads {
    running: bool,
    /// What to look at next: the last list, when more came in during a read.
    next: Option<Vec<Ask>>,
}

impl gpui::Global for Reads {}

/// A drive to look at.
#[derive(Debug, PartialEq, Eq)]
struct Ask {
    root: PathBuf,
    /// A mapped drive: nothing on it or about its disk is asked.
    remote: bool,
    /// It said how full it is, so it can be read. A locked drive can't say.
    ready: bool,
}

/// The drive at `root`, for drawing: cheap.
fn with_look<T>(root: &Path, read: impl FnOnce(&Look) -> T) -> Option<T> {
    let looks = LOOKS.read();
    looks
        .iter()
        .find(|look| same_root(&look.root, root))
        .map(read)
}

/// Whether the drive at `root` was found locked. Cheap: for drawing.
pub(crate) fn is_locked(root: &Path) -> bool {
    with_look(root, |look| look.locked).unwrap_or(false)
}

/// Whether the drive at `root` is a mapped one that isn't connected: opening it connects it.
/// Cheap: for drawing.
pub(crate) fn is_unconnected(root: &Path) -> bool {
    with_look(root, |look| look.unconnected).unwrap_or(false)
}

/// (free, total) bytes to show for the drive at `root` that has `space` on record: none while it
/// isn't connected, when what was read before says nothing about now. Cheap: for drawing.
pub(crate) fn shown_space(root: &Path, space: Option<(u64, u64)>) -> Option<(u64, u64)> {
    space.filter(|_| !is_unconnected(root))
}

/// The words that say so of a drive that isn't connected, `None` for any other: next to its name,
/// and read out with it.
pub(crate) fn state_text(root: &Path) -> Option<String> {
    is_unconnected(root).then(|| t!("sidebar.drive_unconnected").into_owned())
}

/// What the drive at `root` is, as far as is known. Cheap: for drawing.
pub(crate) fn kind(root: &Path) -> DriveLook {
    with_look(root, |look| look.kind).unwrap_or_default()
}

/// The icon the drive at `root` was given in Windows, `side` wide. Cheap: for drawing.
pub(crate) fn own_icon(root: &Path, side: Pixels) -> Option<AnyElement> {
    let frames = with_look(root, |look| look.own.as_ref().map(|own| own.frames.clone()))??;
    let icon = img(move |window: &mut Window, _: &mut App| {
        let px = f32::from(side) * window.scale_factor();
        let frame = frames
            .iter()
            .find(|(size, _)| *size as f32 >= px)
            .or_else(|| frames.last())?;
        Some(Ok(Arc::clone(&frame.1)))
    });
    Some(
        icon.size(side)
            .flex_none()
            .debug_selector(|| "drive-own-icon".to_owned())
            .into_any_element(),
    )
}

/// Notes that `root` is locked (`true`) or not (`false`).
pub(crate) fn set_locked(root: &Path, locked: bool, cx: &mut App) {
    if note(root, locked, |look| &mut look.locked) {
        crate::system_look::reread_drives(cx);
        changed(cx);
    }
}

/// Notes that the mapped drive `root` is out of reach (`true`), or answered (`false`).
pub(crate) fn set_unconnected(root: &Path, unconnected: bool, cx: &mut App) {
    if note(root, unconnected, |look| &mut look.unconnected) {
        log::info!("{}: within reach: {}", root.display(), !unconnected);
        changed(cx);
    }
}

/// The pane listed `path`: a mapped drive it is on is within reach again.
pub(crate) fn answered(path: &Path, cx: &mut App) {
    if let Some(root) = path.ancestors().last().filter(|root| is_unconnected(root)) {
        set_unconnected(root, false, cx);
    }
}

/// Notes `now` in the `field` of the drive at `root`; whether that changed anything.
fn note(root: &Path, now: bool, field: fn(&mut Look) -> &mut bool) -> bool {
    let mut looks = LOOKS.write();
    if let Some(look) = looks.iter_mut().find(|look| same_root(&look.root, root)) {
        return std::mem::replace(field(look), now) != now;
    }
    if now {
        let mut look = Look {
            root: root.to_path_buf(),
            kind: DriveLook::default(),
            own: None,
            locked: false,
            unconnected: false,
        };
        *field(&mut look) = true;
        looks.push(look);
    }
    now
}

fn changed(cx: &mut App) {
    let count = cx.try_global::<DriveLooks>().map_or(0, |looks| looks.0);
    cx.set_global(DriveLooks(count.wrapping_add(1)));
}

/// Looks at the drives among `places` again, in the background. Every pane asks when it gets the
/// places; what comes in during a read is looked at once after it.
pub(crate) fn refresh(shell: &Arc<dyn Shell>, places: &[Place], cx: &mut App) {
    let asks = asks(places);
    let reads = cx.default_global::<Reads>();
    reads.next = Some(asks);
    if std::mem::replace(&mut reads.running, true) {
        return;
    }
    let shell = Arc::clone(shell);
    cx.spawn(async move |cx| {
        loop {
            let next = cx.update(|cx| {
                let reads = cx.default_global::<Reads>();
                let next = reads.next.take();
                reads.running = next.is_some();
                if let Some(asks) = &next {
                    forget_others(asks, cx);
                }
                next
            });
            let Some(mut asks) = next else {
                return;
            };
            // Mapped drives first: about them only records are read, while a local one may have to
            // wake up.
            asks.sort_by_key(|ask| !ask.remote);
            let (tell, told) = flume::unbounded();
            let shell = Arc::clone(&shell);
            crate::explorer::spawn_thread("drive-looks", move || {
                for ask in asks {
                    if tell.send(read(&*shell, ask)).is_err() {
                        return;
                    }
                }
            });
            while let Ok(look) = told.recv_async().await {
                cx.update(|cx| keep(look, cx));
            }
        }
    })
    .detach();
}

/// The drives to look at among `places`.
fn asks(places: &[Place]) -> Vec<Ask> {
    places
        .iter()
        .filter_map(|place| match place.kind {
            PlaceKind::Drive { remote, space } => Some(Ask {
                root: place.path.clone(),
                remote,
                ready: !remote && space.is_some(),
            }),
            _ => None,
        })
        .collect()
}

/// Asks everything about one drive. Background thread.
fn read(shell: &dyn Shell, ask: Ask) -> Look {
    let own = shell
        .drive_icon(&ask.root, ask.ready)
        .and_then(|(file, index)| own_frames(shell, &file, index));
    Look {
        kind: if ask.remote {
            DriveLook::default()
        } else {
            shell.drive_look(&ask.root)
        },
        own,
        locked: !ask.remote && !ask.ready && shell.is_drive_locked(&ask.root),
        // One found out of reach stays so until it answers or its connection is back.
        unconnected: ask.remote
            && (shell.is_drive_unconnected(&ask.root)
                || is_unconnected(&ask.root) && shell.is_connection_lost(&ask.root)),
        root: ask.root,
    }
}

/// The icon `index` of `file` at each of [`FRAMES`]; `None` when it holds none.
fn own_frames(shell: &dyn Shell, file: &Path, index: i32) -> Option<OwnIcon> {
    let mut hash = DefaultHasher::new();
    let frames: Vec<(u32, Arc<RenderImage>)> = FRAMES
        .iter()
        .filter_map(|&px| {
            let picture = shell.icon_resource(file, index, px)?;
            picture.rgba.hash(&mut hash);
            Some((px, crate::media::to_render_image(picture)?))
        })
        .collect();
    (!frames.is_empty()).then(|| OwnIcon {
        stamp: hash.finish(),
        frames,
    })
}

/// Keeps what was read about a drive, and has it drawn if that changed anything.
fn keep(new: Look, cx: &mut App) {
    let shows = |look: &Look| {
        let own = look.own.as_ref().map(|own| own.stamp);
        (look.kind, look.locked, look.unconnected, own)
    };
    // One not kept yet is drawn as the plain drive.
    if with_look(&new.root, shows).unwrap_or_default() == shows(&new) {
        return;
    }
    let old: Vec<Look> = LOOKS
        .write()
        .extract_if(.., |look| same_root(&look.root, &new.root))
        .collect();
    LOOKS.write().push(new);
    for old in old {
        release(old, cx);
    }
    changed(cx);
}

/// Forgets the drives that aren't among `asks` any more.
fn forget_others(asks: &[Ask], cx: &mut App) {
    let gone: Vec<Look> = LOOKS
        .write()
        .extract_if(.., |look| {
            !asks.iter().any(|ask| same_root(&ask.root, &look.root))
        })
        .collect();
    for look in gone {
        release(look, cx);
    }
}

/// Also frees the graphics memory of an icon that isn't drawn any more.
fn release(look: Look, cx: &mut App) {
    for (_, image) in look.own.into_iter().flat_map(|own| own.frames) {
        crate::media::drop_image_later(image, cx);
    }
}

/// Drive roots compare ignoring case (`e:\` and `E:\`).
fn same_root(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn drive(path: &str, remote: bool, space: Option<(u64, u64)>) -> Place {
        Place {
            label: path.to_owned(),
            path: PathBuf::from(path),
            kind: PlaceKind::Drive { remote, space },
        }
    }

    /// Only a local drive that gave no free space may be locked, and nothing is read from it or
    /// from a mapped one.
    #[test]
    fn only_drives_that_said_how_full_they_are_are_read() {
        let mut places = vec![
            drive(r"C:\", false, Some((1, 2))),
            drive(r"E:\", false, None),
            drive(r"Z:\", true, Some((1, 2))),
        ];
        places.push(Place {
            kind: PlaceKind::Phone,
            ..drive("mtp://phone", false, None)
        });
        let ask = |root: &str, remote, ready| Ask {
            root: PathBuf::from(root),
            remote,
            ready,
        };
        assert_eq!(
            asks(&places),
            [
                ask(r"C:\", false, true),
                ask(r"E:\", false, false),
                ask(r"Z:\", true, false),
            ]
        );
    }

    /// A drive noted as locked reads as locked in any case, until it is noted as not; the views
    /// hear of each change, and of nothing else.
    #[gpui::test]
    fn a_drive_stays_locked_until_noted_otherwise(cx: &mut TestAppContext) {
        let root = Path::new(r"Q:\");
        cx.update(|cx| {
            let heard = |cx: &App| cx.try_global::<DriveLooks>().map_or(0, |looks| looks.0);
            assert!(!is_locked(root));
            set_locked(root, false, cx);
            assert_eq!(heard(cx), 0);
            set_locked(root, true, cx);
            assert!(is_locked(Path::new(r"q:\")));
            assert_eq!(heard(cx), 1);
            set_locked(root, true, cx);
            assert_eq!(heard(cx), 1, "already noted");
            set_locked(root, false, cx);
            assert!(!is_locked(root));
            assert_eq!(heard(cx), 2);
        });
    }

    /// #1972: a mapped drive that isn't connected shows no space, not even what it had the last
    /// time, until it is connected again.
    #[gpui::test]
    fn an_unconnected_drive_shows_no_space(cx: &mut TestAppContext) {
        let root = Path::new(r"V:\");
        let mapped = |unconnected| Look {
            root: root.to_path_buf(),
            kind: DriveLook::default(),
            own: None,
            locked: false,
            unconnected,
        };
        cx.update(|cx| {
            assert_eq!(shown_space(root, Some((1, 2))), Some((1, 2)));
            keep(mapped(true), cx);
            assert!(is_unconnected(Path::new(r"v:\")) && state_text(root).is_some());
            assert_eq!(shown_space(root, Some((1, 2))), None);
            keep(mapped(false), cx);
            assert!(!is_unconnected(root) && state_text(root).is_none());
            assert_eq!(shown_space(root, Some((1, 2))), Some((1, 2)));
        });
    }

    /// What was read replaces what was known, and a drive that is gone is forgotten.
    #[gpui::test]
    fn a_drive_is_known_until_it_is_gone(cx: &mut TestAppContext) {
        let stick = |kind| Look {
            root: PathBuf::from(r"W:\"),
            kind,
            own: None,
            locked: false,
            unconnected: false,
        };
        cx.update(|cx| {
            keep(stick(DriveLook::Stick), cx);
            assert_eq!(kind(Path::new(r"w:\")), DriveLook::Stick);
            keep(stick(DriveLook::External), cx);
            assert_eq!(kind(Path::new(r"W:\")), DriveLook::External);
            forget_others(&asks(&[drive(r"C:\", false, None)]), cx);
            assert_eq!(kind(Path::new(r"W:\")), DriveLook::Fixed);
        });
    }
}
