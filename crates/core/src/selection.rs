// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Multi-selection. Tracks selected names, so re-sorting, watcher deltas and filtering
//! never shift the selection onto other items.
//!
//! - `cursor`: keyboard cursor (last touched item); arrow keys move from here.
//! - `anchor`: start of a Shift range selection.
//!
//! Index arguments are positions in the list the caller currently shows (possibly filtered).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hashbrown::{HashMap, HashSet};

use crate::entry::Entry;

/// Source of [`Selection::revision`] values, shared by every selection: a selection replaced by
/// a new one (`Selection::default()`) never comes back with a number an earlier state had, so a
/// cache keyed on the revision can't mistake one for the other.
static REVISIONS: AtomicU64 = AtomicU64::new(1);

/// Selected names plus keyboard cursor and range anchor (see the module docs).
#[derive(Debug, Default, Clone)]
pub struct Selection {
    /// Shared, so that a clone for a background thread costs nothing however many there are.
    names: Arc<HashSet<Arc<str>>>,
    cursor: Option<Arc<str>>,
    anchor: Option<Arc<str>>,
    /// See [`Self::revision`]; 0 for a new, empty selection.
    revision: u64,
}

/// Where the entry named `name` is in `entries`. `hint` is where it was last, looked at before a
/// scan.
pub fn position(entries: &[Entry], name: &str, hint: Option<usize>) -> Option<usize> {
    if let Some(ix) = hint
        && entries.get(ix).is_some_and(|e| &*e.name == name)
    {
        return Some(ix);
    }
    entries.iter().position(|e| &*e.name == name)
}

/// `name` in lower case, into `out`.
fn lower_into(name: &str, out: &mut String) {
    out.clear();
    out.extend(name.chars().flat_map(char::to_lowercase));
}

impl Selection {
    /// Changes whenever the selection does (names, cursor or anchor), so what is derived from it
    /// (e.g. the selection's total size) can be kept until then. Two selections with the same
    /// revision are the same: values are unique across all selections, and a clone keeps its
    /// original's until either changes.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Called by every method that changes the selection (see [`Self::revision`]).
    fn bump_revision(&mut self) {
        self.revision = REVISIONS.fetch_add(1, Ordering::Relaxed);
    }

    /// Number of selected items.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Nothing selected.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Whether the item named `name` is selected.
    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// Selected names, in no particular order.
    pub fn names(&self) -> impl Iterator<Item = &Arc<str>> {
        self.names.iter()
    }

    /// Name of the keyboard cursor item, if any (it may not be selected).
    pub const fn cursor(&self) -> Option<&Arc<str>> {
        self.cursor.as_ref()
    }

    /// Deselects everything and drops the range anchor; the cursor stays.
    pub fn clear(&mut self) {
        if self.names.is_empty() && self.anchor.is_none() {
            return;
        }
        self.names = Arc::default();
        self.anchor = None;
        self.bump_revision();
    }

    /// Selects `names` and nothing else.
    fn replace(&mut self, names: impl IntoIterator<Item = Arc<str>>) {
        self.names = Arc::new(names.into_iter().collect());
    }

    /// Selects only this name (e.g. the folder we just came up from; it may not be loaded yet).
    pub fn select_name(&mut self, name: Arc<str>) {
        self.replace([Arc::clone(&name)]);
        self.cursor = Some(Arc::clone(&name));
        self.anchor = Some(name);
        self.bump_revision();
    }

    /// Selects several names (e.g. pasted items), cursor on the first.
    pub fn select_names(&mut self, names: impl IntoIterator<Item = Arc<str>>) {
        self.replace(names);
        let first = self.names.iter().next().cloned();
        self.anchor.clone_from(&first);
        self.cursor = first;
        self.bump_revision();
    }

    /// Gives names that aren't in `entries` as spelled, but are there in another case, the entry's
    /// spelling. Windows names ignore case, and a name taken from a typed path or one another
    /// program passed may not match the folder's (#7). Returns whether anything changed.
    pub fn adopt_case(&mut self, entries: &[Entry]) -> bool {
        // One pass over the entries for all the names, not one for each: many can be pasted into
        // a big folder.
        let mut missing: HashSet<Arc<str>> = self.names.iter().cloned().collect();
        missing.extend(self.cursor.iter().chain(&self.anchor).cloned());
        for entry in entries {
            if missing.is_empty() {
                break;
            }
            missing.remove(&entry.name);
        }
        let mut lower = String::new();
        let mut wanted: HashMap<String, Vec<Arc<str>>> = HashMap::new();
        for name in missing {
            lower_into(&name, &mut lower);
            wanted.entry(lower.clone()).or_default().push(name);
        }
        let mut listed_as: HashMap<Arc<str>, Arc<str>> = HashMap::new();
        for entry in entries {
            if wanted.is_empty() {
                break;
            }
            lower_into(&entry.name, &mut lower);
            for name in wanted.remove(&lower).unwrap_or_default() {
                listed_as.insert(name, Arc::clone(&entry.name));
            }
        }
        if listed_as.is_empty() {
            return false;
        }
        let respell = |name: &Arc<str>| Arc::clone(listed_as.get(name).unwrap_or(name));
        self.names = Arc::new(self.names.iter().map(respell).collect());
        self.cursor = self.cursor.as_ref().map(respell);
        self.anchor = self.anchor.as_ref().map(respell);
        self.bump_revision();
        true
    }

    /// Sets cursor and anchor without changing the selection (e.g. pre-pointing at a folder after
    /// navigation).
    pub fn set_cursor_name(&mut self, name: Option<Arc<str>>) {
        self.anchor.clone_from(&name);
        self.cursor = name;
        self.bump_revision();
    }

    /// Takes the cursor off the items (it went to a row that isn't one). The selection and the
    /// anchor stay, so a range can go on past that row.
    pub fn leave_cursor(&mut self) {
        if self.cursor.take().is_some() {
            self.bump_revision();
        }
    }

    /// Name of the item the cursor is on.
    pub fn cursor_name(&self) -> Option<&Arc<str>> {
        self.cursor.as_ref()
    }

    /// Cursor position in the list. `hint` is the last known position, checked before a linear
    /// scan.
    pub fn cursor_index(&self, entries: &[Entry], hint: Option<usize>) -> Option<usize> {
        position(entries, self.cursor.as_deref()?, hint)
    }

    /// Click / arrow key: select just this item.
    pub fn select_only(&mut self, entries: &[Entry], ix: usize) {
        let Some(entry) = entries.get(ix) else { return };
        self.replace([Arc::clone(&entry.name)]);
        self.cursor = Some(Arc::clone(&entry.name));
        self.anchor = Some(Arc::clone(&entry.name));
        self.bump_revision();
    }

    /// Ctrl+click / Ctrl+Space: toggle this item and make it the new anchor.
    pub fn toggle(&mut self, entries: &[Entry], ix: usize) {
        let Some(entry) = entries.get(ix) else { return };
        let names = Arc::make_mut(&mut self.names);
        if !names.remove(&entry.name) {
            names.insert(Arc::clone(&entry.name));
        }
        self.cursor = Some(Arc::clone(&entry.name));
        self.anchor = Some(Arc::clone(&entry.name));
        self.bump_revision();
    }

    /// Ctrl+arrow: puts the cursor on `ix` and leaves the selection and the range anchor as they
    /// are.
    pub fn move_cursor(&mut self, entries: &[Entry], ix: usize) {
        let Some(entry) = entries.get(ix) else { return };
        self.cursor = Some(Arc::clone(&entry.name));
        self.bump_revision();
    }

    /// Shift+click / Shift+arrow: select from the anchor to `ix`. With `additive` (Ctrl+Shift)
    /// the existing selection is kept. If the anchor is gone, `ix` becomes the anchor.
    pub fn extend_to(&mut self, entries: &[Entry], ix: usize, additive: bool) {
        let Some(entry) = entries.get(ix) else { return };
        let anchor_ix = self
            .anchor
            .as_deref()
            .and_then(|a| position(entries, a, None))
            .unwrap_or(ix);
        let (lo, hi) = (anchor_ix.min(ix), anchor_ix.max(ix));
        let range = entries[lo..=hi].iter().map(|e| Arc::clone(&e.name));
        if additive {
            Arc::make_mut(&mut self.names).extend(range);
        } else {
            self.replace(range);
        }
        if self.anchor.is_none() {
            self.anchor = Some(Arc::clone(&entry.name));
        }
        self.cursor = Some(Arc::clone(&entry.name));
        self.bump_revision();
    }

    /// Ctrl+A. A few ms for 100k items (only Arc clones and hashing).
    pub fn select_all(&mut self, entries: &[Entry]) {
        self.replace(entries.iter().map(|e| Arc::clone(&e.name)));
        self.bump_revision();
    }

    /// "Invert selection" (#879): selects the items of `entries` that aren't selected and
    /// deselects the ones that are. The cursor and anchor stay.
    pub fn invert(&mut self, entries: &[Entry]) {
        let rest = entries.iter().filter(|e| !self.names.contains(&e.name));
        self.names = Arc::new(rest.map(|e| Arc::clone(&e.name)).collect());
        self.bump_revision();
    }

    /// After a full content replacement, drops names that no longer exist.
    pub fn retain_existing(&mut self, entries: &[Entry]) {
        if self.keep_listed(entries) {
            self.bump_revision();
        }
    }

    /// Drops the selected names that aren't in `entries`; whether there were any. Looks at each
    /// entry once, without making a set of them all.
    fn keep_listed(&mut self, entries: &[Entry]) -> bool {
        if self.names.is_empty() {
            return false;
        }
        let listed = || entries.iter().filter(|e| self.names.contains(&e.name));
        if listed().count() == self.names.len() {
            return false;
        }
        self.names = Arc::new(listed().map(|e| Arc::clone(&e.name)).collect());
        true
    }

    /// Keeps only items in `entries` (the list on screen, e.g. after a filter), dropping the cursor
    /// and range anchor too when their item isn't there. Nothing hidden stays selected, so actions
    /// on the selection can't reach an item the user can't see.
    pub fn retain_visible(&mut self, entries: &[Entry]) {
        if self.names.is_empty() && self.cursor.is_none() && self.anchor.is_none() {
            return;
        }
        let mut changed = self.keep_listed(entries);
        for slot in [&mut self.cursor, &mut self.anchor] {
            if slot
                .as_deref()
                .is_some_and(|name| position(entries, name, None).is_none())
            {
                *slot = None;
                changed = true;
            }
        }
        if changed {
            self.bump_revision();
        }
    }

    /// Drops names reported deleted by the watcher, without scanning the list.
    pub fn remove_names(&mut self, removed: &[Arc<str>]) {
        if removed.iter().any(|name| self.names.contains(name)) {
            let names = Arc::make_mut(&mut self.names);
            for name in removed {
                names.remove(name);
            }
            self.bump_revision();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;

    fn entries(names: &[&str]) -> Vec<Entry> {
        names
            .iter()
            .map(|n| Entry::new(*n, EntryKind::File, 0, None, 0))
            .collect()
    }

    fn selected(sel: &Selection, list: &[Entry]) -> Vec<String> {
        list.iter()
            .filter(|e| sel.contains(&e.name))
            .map(|e| e.name.to_string())
            .collect()
    }

    #[test]
    fn names_in_another_case_take_the_entry_spelling() {
        let list = entries(&["Projects", "readme.md", "Ärger"]);
        let mut sel = Selection::default();
        sel.select_names(["projects".into(), "ärger".into()]);
        assert!(sel.adopt_case(&list));
        assert_eq!(selected(&sel, &list), ["Projects", "Ärger"]);
        assert!(
            sel.cursor_index(&list, None).is_some(),
            "the cursor follows"
        );
        assert!(!sel.adopt_case(&list), "nothing left to fix");
        // An exact match wins; a name that isn't there at all stays as it is.
        let both = entries(&["foo", "Foo"]);
        sel.select_names(["Foo".into(), "gone".into()]);
        assert!(!sel.adopt_case(&both));
        assert_eq!(selected(&sel, &both), ["Foo"]);
    }

    #[test]
    fn click_ctrl_click_shift_click() {
        let list = entries(&["a", "b", "c", "d", "e"]);
        let mut sel = Selection::default();
        sel.select_only(&list, 1);
        assert_eq!(selected(&sel, &list), ["b"]);
        sel.toggle(&list, 3);
        assert_eq!(selected(&sel, &list), ["b", "d"]);
        // Anchor at d, Shift to a: replaced with a..=d.
        sel.extend_to(&list, 0, false);
        assert_eq!(selected(&sel, &list), ["a", "b", "c", "d"]);
        assert_eq!(sel.cursor_index(&list, None), Some(0));
        // Ctrl unselects c, then Ctrl+Shift to e: keeps the selection and adds c..=e.
        sel.toggle(&list, 2);
        assert_eq!(selected(&sel, &list), ["a", "b", "d"]);
        sel.extend_to(&list, 4, true);
        assert_eq!(selected(&sel, &list), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn the_cursor_moves_without_changing_the_selection() {
        let list = entries(&["a", "b", "c", "d"]);
        let mut sel = Selection::default();
        sel.select_only(&list, 0);
        let before = sel.revision();
        sel.move_cursor(&list, 2);
        assert_ne!(sel.revision(), before);
        assert_eq!(selected(&sel, &list), ["a"]);
        assert_eq!(sel.cursor_index(&list, None), Some(2));
        // Ctrl+Space then picks the item the cursor is on.
        sel.toggle(&list, 2);
        assert_eq!(selected(&sel, &list), ["a", "c"]);
        // Past the end nothing moves.
        sel.move_cursor(&list, 9);
        assert_eq!(sel.cursor_index(&list, None), Some(2));
    }

    #[test]
    fn selection_survives_reorder_and_removal() {
        let list = entries(&["a", "b", "c"]);
        let mut sel = Selection::default();
        sel.select_only(&list, 0);
        sel.extend_to(&list, 1, false);
        let reordered = entries(&["c", "b", "a"]);
        assert_eq!(selected(&sel, &reordered), ["b", "a"]);
        assert_eq!(sel.cursor_index(&reordered, Some(1)), Some(1));
        sel.remove_names(&[Arc::from("a")]);
        assert_eq!(sel.len(), 1);
        sel.retain_existing(&entries(&["c"]));
        assert!(sel.is_empty());
    }

    #[test]
    fn retain_visible_drops_hidden_items_cursor_and_anchor() {
        let list = entries(&["a", "b", "c"]);
        let mut sel = Selection::default();
        sel.select_only(&list, 0);
        sel.extend_to(&list, 2, false);
        // A filter leaves only "b" and "x" on screen.
        let shown = entries(&["b", "x"]);
        sel.retain_visible(&shown);
        assert_eq!(selected(&sel, &list), ["b"]);
        assert_eq!(sel.cursor(), None, "cursor was on hidden c");
        // The anchor (a) was hidden too: Shift now starts at the clicked item.
        sel.extend_to(&shown, 1, false);
        assert_eq!(selected(&sel, &shown), ["x"]);
    }

    #[test]
    fn every_change_moves_the_revision() {
        let list = entries(&["a", "b", "c"]);
        let mut sel = Selection::default();
        let mut seen = vec![sel.revision()];
        let mut step = |sel: &Selection, what: &str| {
            assert!(!seen.contains(&sel.revision()), "{what}");
            seen.push(sel.revision());
        };
        sel.select_only(&list, 0);
        step(&sel, "select_only");
        sel.toggle(&list, 1);
        step(&sel, "toggle");
        sel.extend_to(&list, 2, true);
        step(&sel, "extend_to");
        sel.remove_names(&[Arc::from("c")]);
        step(&sel, "remove_names");
        sel.retain_existing(&entries(&["a"]));
        step(&sel, "retain_existing");
        sel.select_all(&list);
        step(&sel, "select_all");
        sel.retain_visible(&entries(&["a", "b"]));
        step(&sel, "retain_visible");
        sel.clear();
        step(&sel, "clear");
        sel.select_name("x".into());
        step(&sel, "select_name");
        sel.select_names(["B".into()]);
        step(&sel, "select_names");
        assert!(sel.adopt_case(&list));
        step(&sel, "adopt_case");
        sel.set_cursor_name(Some("a".into()));
        step(&sel, "set_cursor_name");
        // A fresh selection doesn't reuse a number an earlier state had.
        let mut other = Selection::default();
        other.select_only(&list, 0);
        step(&other, "another selection");
        // Nothing to do: the revision stays.
        let before = sel.revision();
        sel.remove_names(&[Arc::from("gone")]);
        sel.retain_existing(&list);
        assert_eq!(sel.revision(), before);
    }

    /// Invert selection: what was selected isn't, the rest is, and a name the list no longer
    /// has drops out.
    #[test]
    fn invert_swaps_selected_and_unselected() {
        let list = entries(&["a", "b", "c", "d"]);
        let mut sel = Selection::default();
        sel.select_only(&list, 1);
        sel.toggle(&list, 3);
        Arc::make_mut(&mut sel.names).insert("gone".into());
        let before = sel.revision();
        sel.invert(&list);
        assert_eq!(selected(&sel, &list), ["a", "c"]);
        assert!(!sel.contains("gone"));
        assert_ne!(sel.revision(), before);
        sel.invert(&list);
        assert_eq!(selected(&sel, &list), ["b", "d"]);
        sel.clear();
        sel.invert(&list);
        assert_eq!(sel.len(), 4);
    }

    #[test]
    fn select_all_and_missing_anchor() {
        let list = entries(&["a", "b", "c"]);
        let mut sel = Selection::default();
        sel.select_all(&list);
        assert_eq!(sel.len(), 3);
        // Without an anchor, Shift selects only the target.
        let mut fresh = Selection::default();
        fresh.extend_to(&list, 2, false);
        assert_eq!(selected(&fresh, &list), ["c"]);
    }
}
