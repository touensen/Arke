// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The photo wall (#289): a view for folders of pictures, beside Details, Icons and Columns.
//!
//! - Masonry (`photos/layout.rs`): the pictures fill the columns from left to right, each at its own
//!   shape, nothing cropped, with narrow gaps. The column width follows the icon size (Ctrl+wheel and the
//!   view options' slider), remembered per folder with the view.
//! - Shapes and days come from the pictures' headers, read in the background nearest to the screen
//!   first and cached with the thumbnails (`photos/meta.rs`). Until a header is read, its picture
//!   holds a 4:3 place; what comes in is laid out again, keeping what is at the top of the screen
//!   where it is.
//! - A timeline bar over the wall (`photos/dates.rs`) shows the month at the top of the screen,
//!   with the years to jump to and a jump list of months; only when the list runs through time.
//! - Only what is on screen is drawn: the wall is a `uniform_list` of thin bands, and the first band
//!   on screen draws every picture crossing the screen (`view/photos.rs`).
//! - Selecting, the keyboard (Up and Down within a column, Left and Right through the list's order,
//!   Page Up and Down a screen within the column, Home and End), the marquee, dragging, the
//!   context menu and Quick Look work as in the other views.

pub(crate) mod dates;
pub(crate) mod layout;
mod meta;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::motion::Slide;
use arke_core::Entry;
use arke_core::filetype::{FileKind, can_read_photo_header, file_kind, maybe_transport_stream};
use gpui::{Bounds, Context, Pixels, ScrollStrategy, SharedString, Window, point, px};

use super::{Explorer, IconSize, Step, ViewMode, ViewPhotos};
use crate::theme;
use dates::{Day, Mark, Timeline};
use layout::{Frame, Place, Vertical, Wall};

pub(crate) use meta::Found;

/// The shape a picture holds until its header is read: most cameras' 4:3.
const UNKNOWN_PICTURE: f32 = 4. / 3.;
/// A video's frame: 16:9.
const VIDEO: f32 = 16. / 9.;

/// The photo wall's state in a pane.
#[derive(Default)]
pub(crate) struct PhotoWall {
    /// What is known of the pictures' shapes and days (`photos/meta.rs`).
    pub(super) headers: meta::Headers,
    /// The wall as last laid out.
    laid: RefCell<Option<Rc<Laid>>>,
    /// A scroll to an item asked for before the wall was laid out (a new view, a folder that just
    /// opened with an item to select).
    pending_scroll: Cell<Option<(usize, ScrollStrategy)>>,
    /// That scroll only keeps the item in sight ([`Explorer::photo_keep_in_sight`]).
    pending_lenient: Cell<bool>,
    /// The timeline's run the bar showed in the last render, so scrolling to another one draws
    /// the bar again.
    pub(super) shown_run: Cell<Option<usize>>,
    /// The jump list (years and months) is open.
    pub(super) jump_open: bool,
    /// Pictures sliding to their new places after a few came or went (a rename, a delete, a
    /// copy), and the ones that just came fading in.
    pub(super) moves: RefCell<Moves>,
    /// The scrubber's state across frames (`view/photo_scrubber.rs`).
    pub(super) scrubber: Rc<super::view::ScrubberState>,
    /// Where pictures that just went were (their column, the one over them), so one that comes
    /// back (a delete undone) returns to its place.
    gone: RefCell<HashMap<Arc<str>, GoneFrom>>,
    /// The walls before the last few changes of the list, latest last: a list that is as it was
    /// (a delete undone) gets its wall back, the pictures that had filled its end included.
    before: RefCell<Vec<Rc<Laid>>>,
    /// Pictures renamed in place, by their new name: what they were, so the old thumbnail shows
    /// until the new name's is loaded, and they don't fade in as if new.
    pub(super) renamed: RefCell<HashMap<Arc<str>, Entry>>,
    /// The shapes of thumbnails of items with no header to read (videos, documents), once
    /// loaded, for the folder they were seen in: their tiles take them, so a phone's upright
    /// video gets an upright tile.
    thumb_shapes: RefCell<ThumbShapes>,
    /// Counts changes of `thumb_shapes`, so the wall is laid out again.
    thumb_revision: Cell<u64>,
}

/// Thumbnails' shapes (width over height) by name, and the folder they are of.
type ThumbShapes = (Option<std::path::PathBuf>, HashMap<Arc<str>, f32>);

/// Where a picture was: its column, and the one over it (`None`: at the top).
type GoneFrom = (usize, Option<Arc<str>>);

/// At most this many new pictures go into the middle of the wall in place (each looks through
/// the columns for its place); more, and the wall is laid out anew.
const INTO_MIDDLE_AT_MOST: usize = 256;

/// How many pictures that went the wall remembers the places of.
const GONE_AT_MOST: usize = 512;

/// How many earlier walls are kept.
const BEFORE_AT_MOST: usize = 4;

/// At most this many pictures coming and going at once slide: more, and the wall is simply
/// drawn anew (a folder refilled, a big paste).
const MOVES_AT_MOST: usize = 24;

/// Pictures moving after the list changed under the wall.
#[derive(Default)]
pub(crate) struct Moves {
    slides: HashMap<Arc<str>, Slide<(f32, f32)>>,
    appear: HashMap<Arc<str>, Instant>,
    /// Pictures that went, fading out where they were (drawn under the others).
    leaving: Vec<(Entry, layout::Cell, Instant)>,
    /// Tests: how many pictures began to slide and to fade in. On a busy machine the moves
    /// themselves are over before a test looks.
    #[cfg(test)]
    begun: (usize, usize),
}

impl Moves {
    /// How far from its place item `name` is drawn now, and how opaque (it may be fading in).
    pub(crate) fn at(&self, name: &str, now: Instant) -> ((f32, f32), Option<f32>) {
        let offset = self
            .slides
            .get(name)
            .filter(|s| s.live(now))
            .map_or((0., 0.), |s| s.left(now));
        let fade = self
            .appear
            .get(name)
            .map(|at| 1. - crate::motion::remaining(now.saturating_duration_since(*at)))
            .filter(|t| *t < 1.);
        (offset, fade)
    }

    /// Whether anything still moves at `now`; what is over is let go.
    pub(crate) fn live(&mut self, now: Instant) -> bool {
        self.slides.retain(|_, s| s.live(now));
        self.appear
            .retain(|_, at| crate::motion::remaining(now.saturating_duration_since(*at)) > 0.);
        self.leaving
            .retain(|(.., at)| now.saturating_duration_since(*at) < crate::motion::EXIT);
        !self.slides.is_empty() || !self.appear.is_empty() || !self.leaving.is_empty()
    }

    /// The pictures fading out with any part between `top` and `bottom`, and how far each has
    /// faded (0 to 1).
    pub(crate) fn leaving_in(
        &self,
        top: f32,
        bottom: f32,
        now: Instant,
    ) -> Vec<(Entry, layout::Cell, f32)> {
        self.leaving
            .iter()
            .filter(|(_, cell, _)| cell.bottom() >= top && cell.y <= bottom)
            .map(|(entry, cell, at)| {
                let t = now.saturating_duration_since(*at).as_secs_f32()
                    / crate::motion::EXIT.as_secs_f32();
                (entry.clone(), *cell, t.min(1.))
            })
            .filter(|(.., t)| *t < 1.)
            .collect()
    }
}

/// Where the wall's end is for new items (they go on from the last picture there): after
/// the last picture or video that stays. Documents or folders after it (a `notes.txt` sorted
/// last) don't make new pictures before them count as coming into the middle.
fn wall_end(list: &[Entry], places: &[Place]) -> usize {
    let kept = |n: &usize| matches!(places[*n], Place::Was(_));
    let media = |n: &usize| matches!(file_kind(&list[*n]), FileKind::Image | FileKind::Video);
    (0..places.len())
        .rev()
        .find(|n| kept(n) && media(n))
        .or_else(|| (0..places.len()).rev().find(kept))
        .map_or(0, |k| k + 1)
}

/// What [`Laid`] was laid out with: the width, column and gap (as bits), and the headers'
/// revision.
type LayoutKey = (u32, u32, u32, u64);

/// The wall as laid out for one list.
pub(crate) struct Laid {
    list: Arc<Vec<Entry>>,
    key: LayoutKey,
    pub(crate) wall: Wall,
    /// Each item's tile has its picture's own shape (drawn filling it), or stands in for it
    /// (drawn letterboxed in it).
    pub(crate) exact: Vec<bool>,
    pub(crate) timeline: Option<Timeline>,
    /// Each run's label ("July 2024"), for the scrubber's bubble.
    pub(crate) run_labels: Vec<SharedString>,
    /// Each year and how far down the wall its first picture is, for the scrubber's marks.
    pub(crate) year_marks: Vec<(SharedString, f32)>,
    /// Pictures that don't run through time (sorted by name, say): the bar offers to sort them
    /// by date instead, so it stays, and the wall doesn't move up when the order stops
    /// following time.
    pub(crate) sort_hint: bool,
    /// A picture's header wasn't read yet.
    waiting: bool,
    /// A wall laid out from scratch whose shapes are still coming in: how many of its first items
    /// have been looked at and stay in their columns, while the others are laid out anew as their
    /// shapes are read ([`layout::settle`]). `None` once pictures came or went: all stay then.
    settled: Option<usize>,
}

impl Laid {
    /// How many items, from the first on, start above `bottom`.
    fn down_to(&self, bottom: f32) -> usize {
        let last = self.wall.cells.iter().rposition(|c| c.y < bottom);
        last.map_or(0, |ix| ix + 1)
    }

    /// The bar over the wall: the timeline, or the offer to sort by date; nothing for a list
    /// with hardly any pictures.
    pub(crate) fn bar_height(&self) -> Pixels {
        if self.timeline.is_some() || self.sort_hint {
            theme::h_photo_timeline()
        } else {
            px(0.)
        }
    }
}

impl Explorer {
    /// The photo wall is showing the folder (not search results).
    pub(crate) fn photos_active(&self) -> bool {
        self.view_mode == ViewMode::Photos && !self.search.mode
    }

    /// The wall as last laid out, if it was laid out for the list shown now.
    pub(crate) fn photo_laid(&self) -> Option<Rc<Laid>> {
        let laid = self.photos.laid.borrow().clone()?;
        let list = self.view()?;
        Arc::ptr_eq(&laid.list, &list).then_some(laid)
    }

    /// The wall for `list` in a list `width` wide: the last one if nothing changed, else laid out
    /// again, keeping the picture at the top of the screen where it was when only shapes or the
    /// width changed.
    pub(crate) fn photo_wall(&mut self, list: &Arc<Vec<Entry>>, width: Pixels) -> Rc<Laid> {
        let frame = self.photo_frame(width);
        let key = (
            frame.width.to_bits(),
            frame.column.to_bits(),
            frame.gap.to_bits(),
            self.photos.headers.revision + self.photos.thumb_revision.get(),
        );
        if let Some(laid) = self
            .photos
            .laid
            .borrow()
            .as_ref()
            .filter(|l| Arc::ptr_eq(&l.list, list) && l.key == key)
        {
            return Rc::clone(laid);
        }
        let old = self.photos.laid.borrow_mut().take();
        let changed = old.as_ref().filter(|old| {
            !Arc::ptr_eq(&old.list, list)
                && (old.key.0, old.key.1, old.key.2) == (key.0, key.1, key.2)
        });
        if let Some(old) = changed {
            // Before laying out: a wall laid out anew (the list sorted anew) forgets them all, this
            // one too, so going back to the first order doesn't bring an old patched wall back.
            let mut before = self.photos.before.borrow_mut();
            before.push(Rc::clone(old));
            if before.len() > BEFORE_AT_MOST {
                before.remove(0);
            }
        }
        let laid = Rc::new(self.lay_out_photos(list, &frame, key, old.as_deref()));
        if let Some(old) = changed {
            self.note_moves(old, &laid);
        }
        let top = self.photo_scroll_top();
        if let Some(old) = old.filter(|old| Arc::ptr_eq(&old.list, list))
            && let Some(ix) = self.photo_anchor(&old, top)
            && let (Some(before), Some(after)) = (old.wall.cells.get(ix), laid.wall.cells.get(ix))
        {
            self.set_photo_scroll_top(after.y + (top - before.y));
        }
        *self.photos.laid.borrow_mut() = Some(Rc::clone(&laid));
        if let Some((ix, strategy)) = self.photos.pending_scroll.take() {
            if self.photos.pending_lenient.take() {
                self.photo_in_sight(&laid, ix);
            } else {
                self.photo_scroll_in(&laid, ix, strategy);
            }
        }
        laid
    }

    /// The item to keep in place when the wall is laid out again: the keyboard's (the picture
    /// last clicked) while it is on screen, else the first one at the top. The columns change
    /// with the width, so the first at the top may be far from what was being looked at.
    fn photo_anchor(&self, old: &Laid, top: f32) -> Option<usize> {
        let bottom = top + self.photo_view_height(old);
        self.cursor
            .filter(|&ix| {
                old.wall
                    .cells
                    .get(ix)
                    .is_some_and(|c| c.bottom() > top && c.y < bottom)
            })
            .or_else(|| old.wall.first_at(top))
    }

    /// What the wall is laid out in, at the current icon size and density.
    fn photo_frame(&self, width: Pixels) -> Frame {
        let gap = f32::from(theme::photo_gap());
        Frame {
            width: f32::from(width),
            column: f32::from(self.icons.size.photo_column()),
            gap,
            top: gap,
            // Room after the last picture to right-click the folder or drop into it.
            bottom: f32::from(theme::scaled_px(96.)),
            side: f32::from(theme::list_inset()),
        }
    }

    /// The wall for `list`: laid out in place from `old` when only a little changed (a picture
    /// came or went, renamed, a header read), so the columns that didn't change stay as they
    /// were; else from scratch.
    fn lay_out_photos(
        &self,
        list: &Arc<Vec<Entry>>,
        frame: &Frame,
        key: LayoutKey,
        old: Option<&Laid>,
    ) -> Laid {
        let before = old
            .filter(|old| !Arc::ptr_eq(&old.list, list))
            .and_then(|_| self.wall_before(list, key));
        // Where each goes first: it notes the renames, whose shapes come from their old names.
        let in_place = before
            .as_deref()
            .or(old)
            .filter(|old| (old.key.0, old.key.1, old.key.2) == (key.0, key.1, key.2))
            .and_then(|old| {
                let places = if before.is_some() || Arc::ptr_eq(&old.list, list) {
                    (0..list.len()).map(Place::Was).collect()
                } else {
                    self.photo_places(old, list)?
                };
                Some((old, places))
            });
        let mut exact = Vec::with_capacity(list.len());
        let aspects: Vec<f32> = list
            .iter()
            .map(|entry| {
                let (aspect, own) = self.photo_shape(entry);
                exact.push(own);
                aspect
            })
            .collect();
        let waiting = list
            .iter()
            .any(|e| can_read_photo_header(e) && self.photos.headers.get(e).is_none());
        let (wall, settled) = in_place
            .and_then(|(old, places)| {
                let settled = self.photos_settled(old, list, &places);
                if let Some(keep) = settled {
                    let wall = layout::settle(&old.wall, keep, &aspects, frame)?;
                    return Some((wall, settled));
                }
                let end = wall_end(list, &places);
                let wall = layout::rearrange(&old.wall, &places, &aspects, frame, end)?;
                Some((wall, settled))
            })
            .unwrap_or_else(|| {
                self.photos.gone.borrow_mut().clear();
                self.photos.before.borrow_mut().clear();
                self.photos.renamed.borrow_mut().clear();
                (layout::masonry(&aspects, frame), Some(0))
            });
        let timeline = self.photo_timeline(list);
        let (run_labels, year_marks) = timeline.as_ref().map_or_else(Default::default, |t| {
            let labels = t.runs.iter().map(|r| r.period.label().into()).collect();
            let years = t
                .years()
                .into_iter()
                .filter_map(|(year, first)| {
                    let y = wall.cells.get(first)?.y;
                    Some((SharedString::from(year.to_string()), y))
                })
                .collect();
            (labels, years)
        });
        let sort_hint = timeline.is_none()
            && list
                .iter()
                .filter(|e| matches!(file_kind(e), FileKind::Image | FileKind::Video))
                .nth(1)
                .is_some();
        Laid {
            list: Arc::clone(list),
            key,
            wall,
            exact,
            timeline,
            run_labels,
            year_marks,
            sort_hint,
            waiting,
            settled,
        }
    }

    /// [`Laid::settled`] for `list` laid out again from `old`. While a folder just opened reads its
    /// headers (the first ones first), the wall takes shape under a screen that shows no pictures
    /// yet, and nothing is kept, also when the folder is listed again meanwhile. What was on screen
    /// is once the wall was scrolled or all its headers were read (a thumbnail on screen gave its
    /// video a shape, more items came).
    fn photos_settled(
        &self,
        old: &Laid,
        list: &Arc<Vec<Entry>>,
        places: &[Place],
    ) -> Option<usize> {
        let settled = old.settled?;
        let same = Arc::ptr_eq(&old.list, list);
        let stays = |(n, place): (usize, &Place)| *place == Place::Was(n);
        let before = places.get(..old.list.len())?;
        if !same && !before.iter().enumerate().all(stays) {
            return None;
        }
        let top = self.photo_scroll_top();
        if old.waiting && top < 1. {
            return Some(settled);
        }
        Some(settled.max(old.down_to(top + self.photo_view_height(old))))
    }

    /// The latest earlier wall of the same items in the same order as `list`, in the same frame.
    fn wall_before(&self, list: &[Entry], key: LayoutKey) -> Option<Rc<Laid>> {
        let same = |old: &&Rc<Laid>| {
            (old.key.0, old.key.1, old.key.2) == (key.0, key.1, key.2)
                && old.list.len() == list.len()
                && old.list.iter().zip(list).all(|(a, b)| a.name == b.name)
        };
        self.photos.before.borrow().iter().rev().find(same).cloned()
    }

    /// Where each item of `list` goes when the wall `old` is laid out again in place, or `None`
    /// when the wall is to be laid out anew: another folder, the list sorted anew, or more new
    /// pictures in the middle at once than [`INTO_MIDDLE_AT_MOST`].
    ///
    /// A picture that stays keeps its place. One renamed (gone, and a new one of the same size
    /// and time between the same neighbors) keeps its place too; one that comes back after going
    /// (a delete undone) returns to where it was.
    fn photo_places(&self, old: &Laid, list: &[Entry]) -> Option<Vec<Place>> {
        let index: HashMap<&str, usize> = old
            .list
            .iter()
            .enumerate()
            .map(|(i, e)| (&*e.name, i))
            .collect();
        let mut places: Vec<Place> = list
            .iter()
            .map(|e| index.get(&*e.name).map_or(Place::New, |&o| Place::Was(o)))
            .collect();
        let mut taken = vec![false; old.list.len()];
        let mut previous = None;
        for place in &places {
            if let Place::Was(o) = *place {
                // What stays keeps its order, or the list was sorted anew.
                if previous.is_some_and(|p| o < p) {
                    return None;
                }
                previous = Some(o);
                taken[o] = true;
            }
        }
        let kept = taken.iter().filter(|t| **t).count();
        if kept * 2 < old.list.len() {
            return None;
        }
        self.note_renames(old, list, &mut places, &mut taken);
        // Where the pictures that went were; and those that come back.
        let mut gone = self.photos.gone.borrow_mut();
        if gone.len() > GONE_AT_MOST {
            gone.clear();
        }
        for (r, _) in taken.iter().enumerate().filter(|(_, t)| !**t) {
            if let Some((column, over)) = old.wall.slot(r) {
                let over = over.map(|o| Arc::clone(&old.list[o].name));
                gone.insert(Arc::clone(&old.list[r].name), (column, over));
            }
        }
        let new_index: HashMap<&str, usize> = list
            .iter()
            .enumerate()
            .map(|(i, e)| (&*e.name, i))
            .collect();
        for (n, entry) in list.iter().enumerate() {
            if places[n] != Place::New {
                continue;
            }
            if let Some((column, over)) = gone.remove(&*entry.name) {
                let under = match over.as_deref() {
                    // It was at the top of its column.
                    None => Some(None),
                    // Under the same one, if that one is still here; else it is simply new.
                    Some(o) => new_index.get(o).map(|&u| Some(u)),
                };
                if let Some(under) = under {
                    places[n] = Place::Back { column, under };
                }
            }
        }
        let end = wall_end(list, &places);
        let into_middle = places
            .iter()
            .take(end)
            .filter(|p| !matches!(p, Place::Was(_)))
            .count();
        (into_middle <= INTO_MIDDLE_AT_MOST).then_some(places)
    }

    /// Renames among the new items of `places` (a picture gone, and a new one of the same size
    /// and time): one still between the same neighbors keeps its place (`places` and `taken`
    /// say so); one that went elsewhere goes there as new. Either shows its old thumbnail and
    /// shape until its own are read ([`PhotoWall::renamed`]).
    fn note_renames(&self, old: &Laid, list: &[Entry], places: &mut [Place], taken: &mut [bool]) {
        let mut renamed = self.photos.renamed.borrow_mut();
        if renamed.len() > GONE_AT_MOST {
            renamed.clear();
        }
        // In place: the nearest pictures that stay on either side bound where the old one was.
        for n in 0..places.len() {
            if places[n] != Place::New {
                continue;
            }
            let before = places[..n].iter().rev().find_map(|p| match p {
                Place::Was(o) => Some(*o),
                _ => None,
            });
            let after = places[n + 1..].iter().find_map(|p| match p {
                Place::Was(o) => Some(*o),
                _ => None,
            });
            let from = before.map_or(0, |b| b + 1);
            let to = after.unwrap_or(old.list.len());
            let entry = &list[n];
            if let Some(r) = (from..to).find(|&r| {
                !taken[r]
                    && old.list[r].size == entry.size
                    && old.list[r].modified == entry.modified
            }) {
                taken[r] = true;
                places[n] = Place::Was(r);
                renamed.insert(Arc::clone(&entry.name), old.list[r].clone());
            }
        }
        // Elsewhere: by size and time among the pictures gone.
        let mut by_stamp: HashMap<(u64, Option<std::time::SystemTime>), Vec<usize>> =
            HashMap::new();
        for (r, _) in taken.iter().enumerate().filter(|(_, t)| !**t) {
            by_stamp
                .entry((old.list[r].size, old.list[r].modified))
                .or_default()
                .push(r);
        }
        if by_stamp.is_empty() {
            return;
        }
        for (n, entry) in list.iter().enumerate() {
            if places[n] == Place::New
                && let Some(r) = by_stamp
                    .get_mut(&(entry.size, entry.modified))
                    .and_then(Vec::pop)
            {
                renamed.insert(Arc::clone(&entry.name), old.list[r].clone());
            }
        }
    }

    /// The list changed under the wall (same width and sizes): when only a few pictures came or
    /// went, the others slide from where they were and the new ones fade in. A list sorted anew or
    /// another folder is simply drawn.
    fn note_moves(&self, old: &Laid, laid: &Laid) {
        if !crate::motion::enabled() {
            return;
        }
        let before: HashMap<&str, layout::Cell> = old
            .list
            .iter()
            .zip(&old.wall.cells)
            .map(|(e, c)| (&*e.name, *c))
            .collect();
        let added: Vec<&Arc<str>> = laid
            .list
            .iter()
            .map(|e| &e.name)
            .filter(|n| !before.contains_key(&***n))
            .collect();
        let kept = laid.list.len() - added.len();
        let removed = old.list.len().saturating_sub(kept);
        let changed = added.len() + removed;
        if changed == 0 || changed > MOVES_AT_MOST || kept * 2 < old.list.len() {
            return;
        }
        // Farther than a couple of screens, a slide is only a blur: the picture just shows there.
        let reach = self.photo_view_height(old) * 2.;
        let now = Instant::now();
        let mut moves = self.photos.moves.borrow_mut();
        for (entry, cell) in laid.list.iter().zip(&laid.wall.cells) {
            if let Some(was) = before.get(&*entry.name) {
                let (dx, dy) = (was.x - cell.x, was.y - cell.y);
                if (dx.abs() > 0.5 || dy.abs() > 0.5) && dy.abs() < reach {
                    moves.slides.insert(
                        Arc::clone(&entry.name),
                        Slide {
                            from: (dx, dy),
                            started: now,
                        },
                    );
                }
            }
        }
        // Renamed in place: the same picture, nothing new to fade in.
        let renamed = self.photos.renamed.borrow();
        for name in added.into_iter().filter(|n| !renamed.contains_key(&***n)) {
            moves.appear.insert(Arc::clone(name), now);
        }
        #[cfg(test)]
        {
            moves.begun.0 += moves.slides.len();
            moves.begun.1 += moves.appear.len();
        }
        // Gone (not renamed): it fades out where it was while the others close up.
        let staying: std::collections::HashSet<&str> = laid.list.iter().map(|e| &*e.name).collect();
        let sources: std::collections::HashSet<&str> = renamed.values().map(|e| &*e.name).collect();
        for (entry, cell) in old.list.iter().zip(&old.wall.cells) {
            if !staying.contains(&*entry.name) && !sources.contains(&*entry.name) {
                moves.leaving.push((entry.clone(), *cell, now));
            }
        }
    }

    /// The shape `entry`'s tile has, and whether it is its picture's own: a read header gives a
    /// picture's; one not read yet holds 4:3, a video 16:9, anything else a square.
    fn photo_shape(&self, entry: &Entry) -> (f32, bool) {
        if let Some(aspect) = self.photo_meta(entry).and_then(|m| m.aspect()) {
            let shape = layout::tile_aspect(Some(aspect), UNKNOWN_PICTURE);
            return (shape, (shape - aspect).abs() < 1e-3);
        }
        let thumb = {
            let shapes = self.photos.thumb_shapes.borrow();
            (shapes.0.as_deref() == self.current_path())
                .then(|| shapes.1.get(&entry.name).copied())
                .flatten()
        };
        if let Some(aspect) = thumb {
            let shape = layout::tile_aspect(Some(aspect), UNKNOWN_PICTURE);
            return (shape, (shape - aspect).abs() < 1e-3);
        }
        let shape = if can_read_photo_header(entry) {
            UNKNOWN_PICTURE
        } else if file_kind(entry) == FileKind::Video || maybe_transport_stream(entry) {
            VIDEO
        } else {
            1.
        };
        (shape, false)
    }

    /// Counts the thumbnails' shapes noted so far (see [`Self::note_thumb_shape`]).
    pub(crate) fn photo_thumb_revision(&self) -> u64 {
        self.photos.thumb_revision.get()
    }

    /// Notes the shape of `entry`'s thumbnail (`width` × `height`) in folder `dir` when its tile
    /// can't get one from a header (a video, a document): true when that changes the wall, which
    /// is then laid out again (in place: only the tile's column moves).
    pub(crate) fn note_thumb_shape(
        &self,
        dir: &std::path::Path,
        entry: &Entry,
        (width, height): (f32, f32),
    ) -> bool {
        if width <= 0. || height <= 0. || self.photo_meta(entry).and_then(|m| m.aspect()).is_some()
        {
            return false;
        }
        let aspect = width / height;
        let mut shapes = self.photos.thumb_shapes.borrow_mut();
        if shapes.0.as_deref() != Some(dir) {
            *shapes = (Some(dir.to_path_buf()), HashMap::new());
        }
        let known = shapes.1.get(&entry.name).copied();
        if known.is_some_and(|k| (k - aspect).abs() <= k * 0.01) {
            return false;
        }
        shapes.1.insert(Arc::clone(&entry.name), aspect);
        self.photos
            .thumb_revision
            .set(self.photos.thumb_revision.get() + 1);
        true
    }

    /// What is known of `entry`'s picture; for one just renamed in place, what its old name's
    /// header said until the new name's is read, so it keeps its shape and day meanwhile.
    fn photo_meta(&self, entry: &Entry) -> Option<arke_core::photo_meta::PhotoMeta> {
        self.photos.headers.get(entry).or_else(|| {
            let renamed = self.photos.renamed.borrow();
            renamed
                .get(&entry.name)
                .and_then(|old| self.photos.headers.get(old))
        })
    }

    /// The timeline of `list`: pictures and videos by the day they were taken (EXIF), else last
    /// modified.
    fn photo_timeline(&self, list: &[Entry]) -> Option<Timeline> {
        let offset = super::groups::day_buckets(self.services.shell.as_ref()).offset;
        let marks: Vec<Mark> = list
            .iter()
            .map(|entry| {
                if entry.is_dir_like()
                    || !matches!(file_kind(entry), FileKind::Image | FileKind::Video)
                {
                    return Mark::Skip;
                }
                let taken = self.photo_meta(entry).and_then(|m| m.taken).map(|t| Day {
                    year: t.year,
                    month: t.month,
                    day: t.day,
                });
                taken
                    .or_else(|| entry.modified.and_then(|t| Day::of(t, offset)))
                    .map_or(Mark::Undated, Mark::On)
            })
            .collect();
        Timeline::of(&marks)
    }

    /// How far the wall is scrolled down.
    pub(crate) fn photo_scroll_top(&self) -> f32 {
        -f32::from(self.scroll.0.borrow().base_handle.offset().y)
    }

    fn set_photo_scroll_top(&self, top: f32) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        handle.set_offset(point(offset.x, px(-top.max(0.))));
    }

    /// The height the wall is seen in: the list less the timeline bar, "Similar results" under the
    /// wall while filtering, and the list's bottom padding.
    fn photo_view_height(&self, laid: &Laid) -> f32 {
        let list = self.list_bounds.get().size.height;
        let height = if list > px(0.) {
            list
        } else {
            self.measured.screen.0.height
        };
        let below = self.similar_below_height() + theme::s_8();
        f32::from(height - laid.bar_height() - below).max(1.)
    }

    /// Scrolls item `ix` into view as `strategy` says, now if the wall for the current list is
    /// laid out, else once it is.
    pub(crate) fn photo_scroll_to_index(&self, ix: usize, strategy: ScrollStrategy) {
        if let Some(laid) = self.photo_laid() {
            self.photo_scroll_in(&laid, ix, strategy);
        } else {
            self.photos.pending_scroll.set(Some((ix, strategy)));
            self.photos.pending_lenient.set(false);
        }
    }

    /// Keeps item `ix` in sight after the list changed under it (the one after a deleted
    /// picture is picked): no scroll while a third of it shows, so the wall doesn't move under
    /// the pointer because the next picture is tall; else as [`ScrollStrategy::Nearest`].
    pub(crate) fn photo_keep_in_sight(&self, ix: usize) {
        if let Some(laid) = self.photo_laid() {
            self.photo_in_sight(&laid, ix);
        } else {
            self.photos
                .pending_scroll
                .set(Some((ix, ScrollStrategy::Nearest)));
            self.photos.pending_lenient.set(true);
        }
    }

    fn photo_in_sight(&self, laid: &Laid, ix: usize) {
        let Some(cell) = laid.wall.cells.get(ix) else {
            return;
        };
        let view = self.photo_view_height(laid);
        let top = self.photo_scroll_top();
        let shown = (cell.bottom().min(top + view) - cell.y.max(top)).max(0.);
        if shown * 3. < cell.h.min(view) {
            self.photo_scroll_in(laid, ix, ScrollStrategy::Nearest);
        }
    }

    fn photo_scroll_in(&self, laid: &Laid, ix: usize, strategy: ScrollStrategy) {
        let Some(cell) = laid.wall.cells.get(ix) else {
            return;
        };
        let view = self.photo_view_height(laid);
        let top = self.photo_scroll_top();
        let margin = f32::from(theme::photo_gap()) * 2.;
        // A picture taller than the screen shows its top.
        let tall = cell.h + 2. * margin > view;
        let target = match strategy {
            ScrollStrategy::Center if !tall => cell.y + cell.h / 2. - view / 2.,
            ScrollStrategy::Top | ScrollStrategy::Center => cell.y - margin,
            ScrollStrategy::Bottom => cell.bottom() - view + margin,
            ScrollStrategy::Nearest => {
                if cell.y < top + margin || tall {
                    if cell.y >= top && cell.y <= top + view - margin {
                        return;
                    }
                    cell.y - margin
                } else if cell.bottom() > top + view - margin {
                    cell.bottom() - view + margin
                } else {
                    return;
                }
            }
        };
        let max = (laid.wall.height - view).max(0.);
        self.set_photo_scroll_top(target.clamp(0., max));
    }

    /// Where `step` goes on the wall; `None` when it isn't laid out for this list.
    pub(super) fn photo_target(&self, step: Step) -> Option<usize> {
        let laid = self.photo_laid()?;
        let len = laid.wall.len();
        let last = len.checked_sub(1)?;
        let Some(cur) = self.cursor.filter(|&c| c < len) else {
            return Some(if matches!(step, Step::Last) { last } else { 0 });
        };
        let page = self.photo_view_height(&laid);
        Some(match step {
            Step::Prev => laid.wall.step(cur, Vertical::Up).unwrap_or(cur),
            Step::Next => laid.wall.step(cur, Vertical::Down).unwrap_or(cur),
            Step::Left => cur.saturating_sub(1),
            Step::Right => (cur + 1).min(last),
            Step::PageUp => laid.wall.page(cur, -page),
            Step::PageDown => laid.wall.page(cur, page),
            Step::First => 0,
            Step::Last => last,
        })
    }

    /// The items the marquee's box (`area`, in the list's content coordinates) reaches into.
    pub(super) fn photo_marquee(&self, area: Bounds<Pixels>) -> Vec<usize> {
        let Some(laid) = self.photo_laid() else {
            return Vec::new();
        };
        // The wall starts under the timeline bar.
        let bar = laid.bar_height();
        let at = |x: Pixels, y: Pixels| (f32::from(x), f32::from(y - bar));
        laid.wall
            .in_box(at(area.left(), area.top()), at(area.right(), area.bottom()))
    }

    /// Scrolls the wall to item `ix` (a year or month picked on the timeline), its top under the
    /// bar; the selection stays.
    pub(super) fn photo_jump(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.photos.jump_open = false;
        if let Some(laid) = self.photo_laid() {
            self.photo_scroll_in(&laid, ix, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Opens or closes the timeline's jump list.
    pub(super) fn toggle_photo_jump(&mut self, cx: &mut Context<Self>) {
        self.photos.jump_open = !self.photos.jump_open;
        cx.notify();
    }

    /// Closes the jump list; whether it was open (Esc).
    pub(super) fn close_photo_jump(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.photos.jump_open) {
            return false;
        }
        cx.notify();
        true
    }

    /// The view mode is changing to `mode`: leaving the wall stops reading headers.
    pub(super) fn photos_view_changed(&mut self, mode: ViewMode) {
        if mode != ViewMode::Photos {
            self.photos.headers.stop();
            self.photos.jump_open = false;
        }
    }

    /// Headers read in the background arrived.
    pub(super) fn photo_headers_arrived(
        &mut self,
        job: u64,
        batch: Vec<Found>,
        cx: &mut Context<Self>,
    ) {
        if self.photos.headers.take(job, batch) && self.photos_active() {
            cx.notify();
        }
    }

    /// The user picked a picture size on the wall (Ctrl+wheel, the slider): the wall stays, at
    /// that size, remembered for the folder, with the item under the cursor kept in view.
    pub(crate) fn pick_photo_size(&mut self, size: IconSize, cx: &mut Context<Self>) {
        if self.icons.size == size {
            return;
        }
        self.set_icon_size(size);
        if let Some(ix) = self.cursor {
            self.photos
                .pending_scroll
                .set(Some((ix, ScrollStrategy::Center)));
        }
        self.remember_folder_view(cx);
        cx.notify();
    }

    pub(super) fn view_photos(&mut self, _: &ViewPhotos, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Photos, cx);
    }

    /// Tests: the wall's columns and where each item is, as laid out last.
    #[cfg(test)]
    pub(crate) fn photo_cells_for_test(&self) -> Option<(usize, Vec<layout::Cell>)> {
        let laid = self.photos.laid.borrow().clone()?;
        Some((laid.wall.cols(), laid.wall.cells.clone()))
    }

    /// Tests: how many pictures began to slide, and how many to fade in, so far.
    #[cfg(test)]
    pub(crate) fn photo_moves_for_test(&self) -> (usize, usize) {
        self.photos.moves.borrow().begun
    }

    /// Tests: how many pictures' headers are known.
    #[cfg(test)]
    pub(crate) fn photo_headers_known_for_test(&self) -> usize {
        self.photos.headers.known_count()
    }
}
