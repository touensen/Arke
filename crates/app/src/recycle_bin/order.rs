// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What comes into the bin's list, and the order it is in.
//!
//! Every change goes through one door ([`RecycleBin::relist`]): items that were read, a listing
//! that replaces another, another column to sort by. A list that is sorted within a moment is
//! sorted at once; a longer one in the background, as a folder's is, and the page goes on with the
//! list it has until the new one is there whole. Only one sort runs at a time: what comes
//! meanwhile waits and goes into the next one together, so a big bin read in many batches is
//! sorted as often as the PC keeps up with, not for every batch.

use std::collections::HashMap;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::pace::Pace;
use arke_core::sort::NameKey;
use gpui::{Context, Task};

use super::select::{BinItem, keys_of};
use super::{Column, RecycleBin};
use crate::page_filter::ItemFilter;

/// Items that fit are sorted on the UI thread, which avoids a frame with the old list.
static SORT_PACE: Pace = Pace::new(1_000);

/// A change to the list.
#[derive(Default)]
pub(super) struct Change {
    items: Vec<BinItem>,
    /// `items` take the place of those listed, rather than join them.
    replaces: bool,
    /// With them the list is the whole bin.
    whole: bool,
    /// The list is to be in another order.
    sorts: bool,
}

impl Change {
    /// More items were read.
    pub(super) fn more(items: Vec<BinItem>) -> Self {
        Self {
            items,
            ..Self::default()
        }
    }

    /// The listing ended: its items came in as they were read, or are these (`instead`), in place
    /// of those listed.
    pub(super) fn whole(instead: Option<Vec<BinItem>>) -> Self {
        Self {
            replaces: instead.is_some(),
            items: instead.unwrap_or_default(),
            whole: true,
            sorts: false,
        }
    }

    /// Another column to sort by, or the other way round.
    pub(super) fn sorts() -> Self {
        Self {
            sorts: true,
            ..Self::default()
        }
    }

    /// This change, and then `next`.
    fn and_then(self, next: Self) -> Self {
        if next.replaces {
            return next;
        }
        let mut items = self.items;
        items.extend(next.items);
        Self {
            items,
            replaces: self.replaces,
            whole: self.whole || next.whole,
            sorts: self.sorts || next.sorts,
        }
    }

    /// Whether the list has something to come from it.
    const fn brings(&self) -> bool {
        self.whole || !self.items.is_empty()
    }
}

/// What isn't in the list yet.
#[derive(Default)]
pub(super) struct Reordering {
    /// Until the sort that runs has landed.
    waiting: Option<Change>,
    running: Option<Running>,
}

struct Running {
    brings: bool,
    _task: Task<()>,
}

impl Reordering {
    /// Whether items that were read, or the end of their listing, are still to come into the list.
    pub(super) fn brings(&self) -> bool {
        self.running.as_ref().is_some_and(|sort| sort.brings)
            || self.waiting.as_ref().is_some_and(Change::brings)
    }
}

/// A list to sort, with nothing of the page in it.
struct Unsorted {
    listed: Arc<Vec<BinItem>>,
    change: Change,
    by: (Column, bool),
    /// The page will ask for the rows as the selection knows them ([`keys_of`]).
    keyed: bool,
}

struct Sorted {
    items: Vec<BinItem>,
    /// Where each item listed before is now, if it still is.
    places: Vec<Option<usize>>,
    whole: bool,
    keys: Option<Arc<Vec<Entry>>>,
}

impl Unsorted {
    fn len(&self) -> usize {
        let listed = if self.change.replaces {
            0
        } else {
            self.listed.len()
        };
        listed + self.change.items.len()
    }

    fn sort(self) -> Sorted {
        let Change {
            items: added,
            replaces,
            whole,
            ..
        } = self.change;
        let listed = if replaces { &[][..] } else { &self.listed };
        let all: Vec<&BinItem> = listed.iter().chain(&added).collect();
        let order = ordered(&all, self.by);
        let items: Vec<BinItem> = order.iter().map(|&ix| all[ix].clone()).collect();
        let places = if replaces {
            let now: HashMap<&str, usize> = items
                .iter()
                .enumerate()
                .map(|(ix, item)| (&*item.now, ix))
                .collect();
            let place = |item: &BinItem| now.get(&*item.now).copied();
            self.listed.iter().map(place).collect()
        } else {
            let mut places = vec![None; listed.len()];
            for (now, &before) in order.iter().enumerate() {
                if let Some(place) = places.get_mut(before) {
                    *place = Some(now);
                }
            }
            places
        };
        let keys = self.keyed.then(|| Arc::new(keys_of(items.iter())));
        Sorted {
            items,
            places,
            whole,
            keys,
        }
    }
}

impl Sorted {
    /// `rows`, items of the list as it was before, in this one.
    fn follow(&self, rows: &[usize]) -> Arc<[usize]> {
        let mut shows = vec![false; self.items.len()];
        for &row in rows {
            if let Some(now) = self.places.get(row).copied().flatten() {
                shows[now] = true;
            }
        }
        (0..shows.len()).filter(|&ix| shows[ix]).collect()
    }
}

/// `items` sorted by a column, ascending (`true`) or descending: which is first, which next. Ties
/// go by name, so the order is always the same.
fn ordered(items: &[&BinItem], (column, ascending): (Column, bool)) -> Vec<usize> {
    match column {
        // The file list's order, with each name's key made once.
        Column::Name => {
            let keys = NameKey::of_each(items, |item| &item.name);
            ordered_by(items, keys, ascending)
        }
        Column::From => ordered_by(items, items.iter().map(|item| &item.from), ascending),
        Column::Deleted => ordered_by(items, items.iter().map(|item| item.deleted), ascending),
        Column::Size => ordered_by(items, items.iter().map(|item| item.size), ascending),
    }
}

/// `items` in the order of their `keys`. These are sorted side by side in memory: going to an item
/// for each comparison takes longer than the comparison.
fn ordered_by<K: Ord>(
    items: &[&BinItem],
    keys: impl IntoIterator<Item = K>,
    ascending: bool,
) -> Vec<usize> {
    let mut keyed: Vec<(K, usize)> = keys.into_iter().zip(0..).collect();
    keyed.sort_by(|(a, x), (b, y)| {
        let order = a.cmp(b);
        let turned = if ascending { order } else { order.reverse() };
        turned.then_with(|| items[*x].name.cmp(&items[*y].name))
    });
    keyed.into_iter().map(|(_, ix)| ix).collect()
}

impl RecycleBin {
    /// Makes `change` to the list, keeping what is still in it selected. While filtered, the rows
    /// shown follow their items into the new list until the filter has matched it (at once for a
    /// short list), so a row never stands for another item.
    pub(super) fn relist(&mut self, change: Change, cx: &mut Context<Self>) {
        let waiting = self.reordering.waiting.take().unwrap_or_default();
        self.reordering.waiting = Some(waiting.and_then(change));
        self.sort_waiting(cx);
    }

    /// Sorts what waits into the list, unless a sort is running: it goes after that one.
    fn sort_waiting(&mut self, cx: &mut Context<Self>) {
        if self.reordering.running.is_some() {
            return;
        }
        let Some(change) = self.reordering.waiting.take() else {
            return;
        };
        if change.items.is_empty() && !change.replaces && !change.sorts {
            // Every item is in the list already, and in order.
            if change.whole {
                self.listed_whole(cx);
            }
            return;
        }
        let brings = change.brings();
        let unsorted = Unsorted {
            listed: Arc::clone(&self.items),
            change,
            by: self.sort,
            keyed: self.shown.is_none() && self.selects(),
        };
        let len = unsorted.len();
        if SORT_PACE.fits(len) {
            let sorted = SORT_PACE.time(len, || unsorted.sort());
            self.land_sorted(sorted, cx);
            return;
        }
        let sorted = cx
            .background_executor()
            .spawn(async move { SORT_PACE.time(len, || unsorted.sort()) });
        let task = cx.spawn(async move |this, cx| {
            let sorted = sorted.await;
            let _ = this.update(cx, |this, cx| {
                this.reordering.running = None;
                this.land_sorted(sorted, cx);
                this.sort_waiting(cx);
                cx.notify();
            });
        });
        self.reordering.running = Some(Running {
            brings,
            _task: task,
        });
    }

    fn land_sorted(&mut self, mut sorted: Sorted, cx: &mut Context<Self>) {
        self.shown = self.shown.take().map(|rows| sorted.follow(&rows));
        let items = Arc::new(std::mem::take(&mut sorted.items));
        let before = std::mem::replace(&mut self.items, items);
        if !SORT_PACE.fits(before.len()) {
            // Letting go of that many items takes a moment too.
            cx.background_executor()
                .spawn(async move { drop(before) })
                .detach();
        }
        self.revision = self.revision.wrapping_add(1);
        let keys = sorted.keys.filter(|_| self.shown.is_none());
        self.rows_changed(keys);
        if self.filter.is_active() {
            ItemFilter::refilter(self, cx);
        }
        if sorted.whole {
            self.listed_whole(cx);
        }
    }

    /// The list is the whole bin.
    fn listed_whole(&mut self, cx: &mut Context<Self>) {
        self.loaded = true;
        self.complete = true;
        // Empty or Restore all asked for from the sidebar while the bin was listing.
        if let Some(job) = self.queued_ask.take() {
            self.ask_all(job, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::RecycledItem;

    fn item(now: &str, name: &str, size: u64) -> BinItem {
        BinItem::from(RecycledItem {
            now: now.to_owned(),
            name: name.to_owned(),
            from: "o".into(),
            deleted: None,
            size,
            is_dir: false,
        })
    }

    fn sort(listed: Vec<BinItem>, change: Change, by: (Column, bool)) -> Sorted {
        let unsorted = Unsorted {
            listed: Arc::new(listed),
            change,
            by,
            keyed: false,
        };
        unsorted.sort()
    }

    fn places(sorted: &Sorted) -> Vec<&str> {
        sorted.items.iter().map(|item| &*item.now).collect()
    }

    /// The rows a filter shows stay with their items when others are sorted in before them, and
    /// when another listing no longer has some of them.
    #[test]
    fn rows_follow_their_items_into_the_new_list() {
        let listed = || vec![item("b", "b.txt", 1), item("d", "d.txt", 1)];
        let by = (Column::Name, true);
        let more = Change::more(vec![item("a", "a.txt", 1), item("c", "c.txt", 1)]);
        let sorted = sort(listed(), more, by);
        assert_eq!(places(&sorted), ["a", "b", "c", "d"]);
        assert_eq!(*sorted.follow(&[0, 1]), [1, 3]);
        assert_eq!(*sorted.follow(&[1]), [3]);

        let again = Change::whole(Some(vec![item("d", "d.txt", 1), item("c", "c.txt", 1)]));
        let sorted = sort(listed(), again, by);
        assert_eq!(places(&sorted), ["c", "d"]);
        assert_eq!(*sorted.follow(&[0, 1]), [1], "b is gone");
    }

    /// Names sort as a folder's do, and equal sizes by name whichever way the sizes go.
    #[test]
    fn items_sort_by_a_column_and_then_by_name() {
        let listed = || {
            vec![
                item("1", "file 10", 5),
                item("2", "file 9", 7),
                item("3", "File 1", 5),
            ]
        };
        let sorted = |by| {
            let sorted = sort(listed(), Change::sorts(), by);
            places(&sorted).join("")
        };
        assert_eq!(sorted((Column::Name, true)), "321");
        assert_eq!(sorted((Column::Name, false)), "123");
        assert_eq!(sorted((Column::Size, true)), "312");
        assert_eq!(sorted((Column::Size, false)), "231");
    }

    /// Changes that wait for a sort go into the next one together, and a listing that replaces
    /// the list replaces what waited too.
    #[test]
    fn changes_that_wait_go_in_together() {
        let more = |now| Change::more(vec![item(now, now, 1)]);
        let both = more("a").and_then(more("b")).and_then(Change::whole(None));
        assert_eq!(both.items.len(), 2);
        assert!(both.whole && !both.replaces && both.brings());

        let sorted = more("a").and_then(Change::sorts());
        assert!(sorted.sorts && sorted.brings());
        assert!(!Change::sorts().brings());

        let other = both.and_then(Change::whole(Some(vec![item("c", "c", 1)])));
        assert_eq!(other.items.len(), 1);
        assert!(other.replaces);
        // Items of the listing after it join it.
        let joined = other.and_then(more("d"));
        assert!(joined.replaces);
        assert_eq!(joined.items.len(), 2);
    }
}
