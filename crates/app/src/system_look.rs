// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system's own icons for files, folders and drives, in place of Arke's (#500, Settings ›
//! Appearance › File icons).
//!
//! Every view draws these icons through a few functions (`explorer::kind_icon`, `typed_icon`,
//! `assets::place_visual`, `assets::tinted`...), which go through [`icon`]: with the setting off
//! that is one look at a flag.
//!
//! - One picture is kept for each kind of thing (a folder, a type of file, a drive) and size, not
//!   for each file, and it is read once, on a background thread. A folder of ten thousand photos
//!   asks for two. Kinds that look the same (every type nothing opens has the blank page) share
//!   one picture, no bigger than it is drawn.
//! - Until a picture is there its place stays empty (or shows another size of it), rather than
//!   Arke's icon that is about to change; a drive, which may take long to answer, shows Arke's.
//!   Where the system has none, Arke's stays.
//! - Icons are read again when the system says they changed, the old ones shown until then.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use gpui::{
    AnyElement, App, Global, IntoElement, ObjectFit, Pixels, RenderImage, RenderOnce, Window, div,
    img, prelude::*,
};

use parking_lot::Mutex;

use crate::explorer::spawn_thread;
use crate::media::{MediaStore, drop_image_later, fit_icon, icon_source_px, to_render_image};
use crate::shell::{Shell, SystemIcon};

/// Whether the system's icons are drawn, as set in Settings.
static ON: AtomicBool = AtomicBool::new(false);

/// Whether files, folders and drives have the system's icons. Cheap: for drawing.
pub(crate) fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Draws the system's icons from now on (`on`), or Arke's.
pub(crate) fn set(on: bool, cx: &mut App) {
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    if !on {
        forget(cx);
    }
    // Folders of Windows' own kinds are looked at again: which icon they get depends on this.
    MediaStore::reread_icons(cx);
    // Every view draws icons.
    cx.refresh_windows();
}

/// The sizes pictures are kept at; one is drawn from the next larger. An icon file has most of
/// these; for the others a larger one is shrunk.
const SIDES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn side_for(px: u32) -> u32 {
    SIDES
        .into_iter()
        .find(|side| *side >= px)
        .unwrap_or(SIDES[SIDES.len() - 1])
}

type Picture = Arc<RenderImage>;

/// One size of an icon.
#[derive(Default)]
struct Size {
    answer: Shown,
    /// It is being read.
    asked: bool,
    /// It is to be read again when it is next drawn.
    stale: bool,
}

/// The icons read so far.
struct Icons {
    kept: HashMap<SystemIcon, HashMap<u32, Size>>,
    shell: Arc<dyn Shell>,
    asks: flume::Sender<(SystemIcon, u32)>,
    answers: flume::Sender<Answer>,
    looks: Arc<Looks>,
}

type Answer = (SystemIcon, u32, Option<Picture>);

/// The pictures kept, by a hash of what they show.
#[derive(Default)]
pub(crate) struct Looks(Mutex<HashMap<u64, Vec<Weak<RenderImage>>>>);

impl Looks {
    /// The icon of `of`, `side` wide: the picture kept already if it looks the same. For the
    /// threads that read.
    pub(crate) fn read(
        &self,
        shell: &dyn Shell,
        of: &SystemIcon,
        side: u32,
    ) -> Option<Arc<RenderImage>> {
        let picture = shell
            .system_icon(of, side)
            .and_then(|icon| fit_icon(icon, side))
            .and_then(to_render_image)?;
        let mut hasher = DefaultHasher::new();
        picture.as_bytes(0).hash(&mut hasher);
        let mut kept = self.0.lock();
        kept.retain(|_, alike| {
            alike.retain(|picture| picture.strong_count() > 0);
            !alike.is_empty()
        });
        let alike = kept.entry(hasher.finish()).or_default();
        let same = alike.iter().filter_map(Weak::upgrade).find(|other| {
            other.size(0) == picture.size(0) && other.as_bytes(0) == picture.as_bytes(0)
        });
        let shown = same.unwrap_or_else(|| {
            alike.push(Arc::downgrade(&picture));
            picture
        });
        drop(kept);
        Some(shown)
    }
}

impl Global for Icons {}

/// What the system answered, and so what to draw in an icon's place.
#[derive(Clone, Default)]
enum Shown {
    Picture(Picture),
    /// Nothing yet.
    #[default]
    Waiting,
    /// It has no such icon.
    Missing,
}

impl Shown {
    fn into_picture(self) -> Option<Picture> {
        match self {
            Self::Picture(picture) => Some(picture),
            Self::Waiting | Self::Missing => None,
        }
    }
}

/// Starts the thread the icons are read on, the first time one is drawn. `None` before the first
/// tab: nothing knows the system yet.
fn start(cx: &mut App) -> Option<()> {
    if cx.has_global::<Icons>() {
        return Some(());
    }
    let shell = MediaStore::existing(cx)?.read(cx).shell();
    let (asks, asked) = flume::unbounded::<(SystemIcon, u32)>();
    let (answers, answered) = flume::unbounded::<Answer>();
    let looks = Arc::<Looks>::default();
    {
        let (shell, looks) = (Arc::clone(&shell), Arc::clone(&looks));
        let answers = answers.clone();
        spawn_thread("system-icons", move || {
            for (of, side) in asked {
                let picture = looks.read(&*shell, &of, side);
                if answers.send((of, side, picture)).is_err() {
                    return;
                }
            }
        });
    }
    cx.set_global(Icons {
        kept: HashMap::new(),
        shell,
        asks,
        answers,
        looks,
    });
    cx.spawn(async move |cx| {
        while let Ok(first) = answered.recv_async().await {
            // Those that came meanwhile are drawn with it.
            let batch: Vec<Answer> = std::iter::once(first).chain(answered.try_iter()).collect();
            cx.update(|cx| {
                let mut changed = false;
                for (of, side, picture) in batch {
                    changed |= keep(of, side, picture, cx);
                }
                // Any view may draw any of them.
                if changed {
                    cx.refresh_windows();
                }
            });
        }
    })
    .detach();
    crate::droppable::register(cx, "the system's icons", |cx, reason| {
        if reason == crate::droppable::Reason::NoWindow {
            forget(cx);
        }
    });
    Some(())
}

/// Keeps the answer; `false` when it is the one kept already.
fn keep(of: SystemIcon, side: u32, picture: Option<Picture>, cx: &mut App) -> bool {
    let old = {
        let kept = cx
            .global_mut::<Icons>()
            .kept
            .entry(of)
            .or_default()
            .entry(side)
            .or_default();
        kept.asked = false;
        let same = match (&kept.answer, &picture) {
            (Shown::Picture(old), Some(new)) => Arc::ptr_eq(old, new),
            (Shown::Missing, None) => true,
            _ => false,
        };
        if same {
            return false;
        }
        let answer = picture.map_or(Shown::Missing, Shown::Picture);
        std::mem::replace(&mut kept.answer, answer)
    };
    // Another kind may look like it.
    if let Some(old) = old.into_picture()
        && Arc::strong_count(&old) == 1
    {
        drop_image_later(old, cx);
    }
    true
}

/// Lets go of every icon.
fn forget(cx: &mut App) {
    if !cx.has_global::<Icons>() {
        return;
    }
    let kept = std::mem::take(&mut cx.global_mut::<Icons>().kept);
    let pictures = kept.into_values().flat_map(HashMap::into_values);
    for picture in pictures.filter_map(|size| size.answer.into_picture()) {
        drop_image_later(picture, cx);
    }
}

/// A drive came or went, or was locked or unlocked: the drives' icons may be others now.
pub(crate) fn reread_drives(cx: &mut App) {
    reread(|of| matches!(of, SystemIcon::Drive(_)), cx);
}

/// The icons that `which` names may have changed: each is read again when it is next drawn, and
/// shown as it was until then.
pub(crate) fn reread(which: impl Fn(&SystemIcon) -> bool, cx: &mut App) {
    if !cx.has_global::<Icons>() {
        return;
    }
    let icons = cx.global_mut::<Icons>();
    let changed = icons.kept.iter_mut().filter(|(of, _)| which(of));
    let mut any = false;
    for size in changed.flat_map(|(_, sizes)| sizes.values_mut()) {
        size.stale = true;
        any = true;
    }
    if any {
        cx.refresh_windows();
    }
}

/// The icon of `of` for one drawn `px` physical pixels wide, asking for it when it isn't known.
fn shown(of: &SystemIcon, px: u32, cx: &mut App) -> Shown {
    let side = side_for(px);
    let known = |cx: &App| {
        let kept = cx.try_global::<Icons>()?.kept.get(of)?.get(&side)?;
        Some((kept.answer.clone(), kept.asked, kept.stale))
    };
    let (answer, asked, stale) = known(cx).unwrap_or_default();
    let waiting = matches!(answer, Shown::Waiting);
    if !asked && (waiting || stale) {
        if start(cx).is_none() {
            return Shown::Missing;
        }
        ask(of, side, cx);
    }
    if waiting {
        return another_size(of, side, cx).map_or(Shown::Waiting, Shown::Picture);
    }
    answer
}

fn ask(of: &SystemIcon, side: u32, cx: &mut App) {
    let icons = cx.global_mut::<Icons>();
    let kept = icons
        .kept
        .entry(of.clone())
        .or_default()
        .entry(side)
        .or_default();
    kept.asked = true;
    kept.stale = false;
    if matches!(of, SystemIcon::Drive(_)) {
        // A disk that takes its time holds up no other icon.
        let (shell, answers, of) = (Arc::clone(&icons.shell), icons.answers.clone(), of.clone());
        let looks = Arc::clone(&icons.looks);
        spawn_thread("system-icon-drive", move || {
            let picture = looks.read(&*shell, &of, side);
            let _ = answers.send((of, side, picture));
        });
    } else {
        // Fails only when the thread is gone, which it never is.
        let _ = icons.asks.send((of.clone(), side));
    }
}

/// The size of `of` nearest to `side` that is there.
fn another_size(of: &SystemIcon, side: u32, cx: &App) -> Option<Picture> {
    let sizes = cx.try_global::<Icons>()?.kept.get(of)?;
    sizes
        .iter()
        .filter_map(|(other, size)| match &size.answer {
            Shown::Picture(picture) => Some((other.abs_diff(side), picture)),
            Shown::Waiting | Shown::Missing => None,
        })
        .min_by_key(|(off, _)| *off)
        .map(|(_, picture)| Arc::clone(picture))
}

/// The icon of what `of` says, `side` wide: the system's when those are on and it has one, else
/// Arke's, which `arke` draws.
pub(crate) fn icon(
    of: impl FnOnce() -> SystemIcon,
    side: Pixels,
    arke: impl FnOnce() -> AnyElement + 'static,
) -> AnyElement {
    if !is_on() {
        return arke();
    }
    sample(of(), side, arke)
}

/// [`icon`] whether or not the system's icons are on: to show what they look like.
pub(crate) fn sample(
    of: SystemIcon,
    side: Pixels,
    arke: impl FnOnce() -> AnyElement + 'static,
) -> AnyElement {
    IconOf { of, side, arke }.into_any_element()
}

#[derive(IntoElement)]
struct IconOf<F: FnOnce() -> AnyElement + 'static> {
    of: SystemIcon,
    side: Pixels,
    arke: F,
}

impl<F: FnOnce() -> AnyElement + 'static> RenderOnce for IconOf<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { of, side, arke } = self;
        let px = icon_source_px(f32::from(side), window.scale_factor());
        match shown(&of, px, cx) {
            Shown::Picture(picture) => img(picture)
                .size(side)
                .flex_none()
                .object_fit(ObjectFit::Contain)
                .debug_selector(move || format!("system-icon {of:?}"))
                .into_any_element(),
            Shown::Waiting if !matches!(of, SystemIcon::Drive(_)) => {
                div().size(side).flex_none().into_any_element()
            }
            Shown::Waiting | Shown::Missing => arke(),
        }
    }
}
