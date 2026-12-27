// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where along the list the items lit are: a mark each beside its scrollbar, so those off the
//! screen are found too.
//!
//! Which items they are is worked out in the background, once for each list and state of the tags:
//! the list may be of a hundred thousand. How far down each is, is asked of the view as it is laid
//! out. The List view, whose columns run sideways, has no such marks, nor have search results,
//! which are what was asked for already.

use std::cell::RefCell;
use std::rc::Rc;

use arke_core::tags::{TagColor, TagId, row_key};
use gpui::{Context, Task};

use super::Explorer;
use crate::explorer::groups::{GridGroups, Groups, ListOf};
use crate::explorer::photos::Laid;
use crate::tags::TagStore;

/// Items lit, by their place in the list, and the color of the tag each is lit for.
type Lit = Rc<Vec<(usize, TagColor)>>;

#[derive(Default)]
pub(super) struct LitPlaces {
    /// The list, state of the tags and tags lit it is worked out for, or being.
    of: Option<(ListOf, u64, Vec<TagId>)>,
    lit: Lit,
    task: Option<Task<()>>,
    laid: RefCell<Option<LaidOut>>,
}

/// How far down the list each item lit is, as it was laid out last.
struct LaidOut {
    of: Layout,
    /// From the top, as a part of the whole.
    marks: Rc<Vec<(f32, TagColor)>>,
}

/// What the places on the screen follow from.
struct Layout {
    lit: Lit,
    rows: usize,
    cols: usize,
    /// The row "Similar results" is before.
    similar: Option<usize>,
    groups: Option<Rc<Groups>>,
    grid: Option<Rc<GridGroups>>,
    wall: Option<Rc<Laid>>,
}

impl Layout {
    fn is(&self, other: &Self) -> bool {
        fn same<T>(a: Option<&Rc<T>>, b: Option<&Rc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        Rc::ptr_eq(&self.lit, &other.lit)
            && (self.rows, self.cols, self.similar) == (other.rows, other.cols, other.similar)
            && same(self.groups.as_ref(), other.groups.as_ref())
            && same(self.grid.as_ref(), other.grid.as_ref())
            && same(self.wall.as_ref(), other.wall.as_ref())
    }
}

impl Explorer {
    /// Before each render: works out which items are lit, when that changed.
    pub(super) fn sync_lit_places(&mut self, cx: &mut Context<Self>) {
        let lit = &self.tagging.glow.now;
        let wanted = if lit.is_empty() || self.search.mode || self.flow_active() {
            None
        } else {
            self.view().zip(TagStore::try_global(cx))
        };
        let Some((entries, store)) = wanted else {
            if self.tagging.places.of.is_some() {
                self.tagging.places = LitPlaces::default();
            }
            return;
        };
        let items = store.read(cx).items();
        let revision = items.revision();
        let places = &self.tagging.places;
        if places.of.as_ref().is_some_and(|(of, at, tags)| {
            of.is(&entries) && *at == revision && *tags == self.tagging.glow.now
        }) {
            return;
        }
        let Some(folder) = self.current_path().map(arke_core::path::key) else {
            return;
        };
        let tagged = items.lit_below(&folder, lit);
        self.tagging.places.of = Some((ListOf::new(&entries), revision, lit.clone()));
        if tagged.is_empty() {
            self.tagging.places.lit = Lit::default();
            self.tagging.places.task = None;
            return;
        }
        // Those lit until now stay until the new ones are known: moving from tag to tag, the
        // marks change at once.
        let found = cx.background_executor().spawn(async move {
            let mut found = Vec::new();
            for (ix, entry) in entries.iter().enumerate() {
                if let Some(tag) = tagged.get(&row_key(&folder, &entry.name)) {
                    found.push((ix, *tag));
                    if found.len() == tagged.len() {
                        break;
                    }
                }
            }
            found
        });
        self.tagging.places.task = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                let known = crate::tags::tags(cx);
                let color = |id: TagId| known.iter().find(|tag| tag.id == id).map(|t| t.color);
                let lit = found
                    .into_iter()
                    .filter_map(|(ix, tag)| Some((ix, color(tag)?)))
                    .collect();
                this.tagging.places.lit = Rc::new(lit);
                cx.notify();
            });
        }));
    }

    /// The marks beside the scrollbar, by how far down the list they are.
    pub(in crate::explorer) fn lit_marks(&self) -> Option<Rc<Vec<(f32, TagColor)>>> {
        let places = &self.tagging.places;
        if places.lit.is_empty() || self.tagging.glow.now.is_empty() {
            return None;
        }
        let of = Layout {
            lit: Rc::clone(&places.lit),
            rows: self.measured.laid_items,
            cols: self.measured.grid_cols,
            similar: self.similar_row().map(|(at, _)| at),
            groups: self.groups(),
            grid: self.grid_groups(),
            wall: self.photos_active().then(|| self.photo_laid()).flatten(),
        };
        let mut laid = places.laid.borrow_mut();
        if let Some(laid) = laid.as_ref().filter(|laid| laid.of.is(&of)) {
            return Some(Rc::clone(&laid.marks));
        }
        let rows = of.rows.max(1) as f32;
        let down = |ix: usize| {
            if let Some(laid) = &of.wall {
                let cell = laid.wall.cells.get(ix)?;
                return Some((cell.y + cell.h / 2.) / laid.wall.height.max(1.));
            }
            Some((self.row_at(ix) as f32 + 0.5) / rows)
        };
        let marks: Vec<(f32, TagColor)> = places
            .lit
            .iter()
            .filter_map(|(ix, color)| Some((down(*ix)?, *color)))
            .collect();
        let marks = Rc::new(marks);
        *laid = Some(LaidOut {
            of,
            marks: Rc::clone(&marks),
        });
        Some(marks)
    }

    #[cfg(test)]
    pub(crate) fn lit_places(&self) -> Vec<usize> {
        self.tagging.places.lit.iter().map(|(ix, _)| *ix).collect()
    }
}
