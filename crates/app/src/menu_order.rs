// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The order of Arke's context menu entries as Arke 0.13 and earlier let them be dragged in
//! Settings › Context menu (#263): read only to make the layout that draws the menus as that
//! order did (`menu_layout::from_old_order`, settings version 3).
//!
//! Each entry had a stable key ([`DEFAULT`]). `Settings::menu_order` holds the keys in the order
//! they were dragged to, empty for the built-in one. Keys it doesn't know were ignored, and an
//! entry it doesn't mention kept its built-in place, right after the entry before it there.
//!
//! A menu was sorted by the order, rows without a key of their own staying with the one before
//! them. The groups between separators stayed as built, and an entry moved away from its group
//! joined the one it was moved into ([`arrange`]).

/// The entries in their built-in order: a folder's menu, top to bottom (the folder
/// background's "View" with the "New" it comes after there).
pub(crate) const DEFAULT: [&str; 20] = [
    "open",
    "new_tab",
    "new",
    "view",
    "search_folder",
    "pin",
    "terminal",
    "archive",
    "set_background",
    "import_settings",
    "move_new_folder",
    "new_window",
    "open_with",
    "shelf",
    "cloud",
    "copy_path",
    "relative_path",
    "reveal",
    "properties",
    "more_options",
];

/// `stored` as a whole order: its known keys in its order (each once), then each key it doesn't
/// mention right after the one before it in the built-in order.
pub(crate) fn resolve(stored: &[String]) -> Vec<&'static str> {
    let mut order: Vec<&'static str> = Vec::with_capacity(DEFAULT.len());
    for key in stored {
        if let Some(known) = DEFAULT.iter().find(|k| **k == key.as_str())
            && !order.contains(known)
        {
            order.push(*known);
        }
    }
    for (ix, key) in DEFAULT.iter().enumerate() {
        if order.contains(key) {
            continue;
        }
        let after = DEFAULT[..ix]
            .iter()
            .rev()
            .find_map(|prev| order.iter().position(|k| k == prev));
        order.insert(after.map_or(0, |at| at + 1), *key);
    }
    order
}

/// Each entry's place in a custom order, by its index in [`DEFAULT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ranks([u8; DEFAULT.len()]);

impl Ranks {
    fn of(self, key: &str) -> Option<u8> {
        DEFAULT.iter().position(|k| *k == key).map(|ix| self.0[ix])
    }
}

/// The places of `order`, or `None` for the built-in order (nothing to rearrange).
pub(crate) fn ranks_of(order: &[&'static str]) -> Option<Ranks> {
    if order == DEFAULT.as_slice() {
        return None;
    }
    let mut ranks = [0; DEFAULT.len()];
    for (place, key) in order.iter().enumerate() {
        if let Some(ix) = DEFAULT.iter().position(|k| k == key) {
            ranks[ix] = u8::try_from(place).unwrap_or(u8::MAX);
        }
    }
    Some(Ranks(ranks))
}

/// What an entry is to the order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// One of [`DEFAULT`] (one with an unknown key stays right after the entry before it).
    Key(&'static str),
    Separator,
}

/// `entries`, as a menu is built, in the order of `ranks`. Rows of the same entry keep their
/// order. The entries that stay in their built order (the longest run of them) keep their
/// groups; a moved one joins the group of the entry it lands after (before, at the top), and a
/// separator from `separator` goes between groups. Separators may end up at an end.
pub(crate) fn arrange<T>(
    entries: Vec<T>,
    ranks: Ranks,
    slot: impl Fn(&T) -> Slot,
    separator: impl Fn() -> T,
) -> Vec<T> {
    // (place, row in the built menu, group, entry)
    let mut placed: Vec<(u16, usize, usize, T)> = Vec::with_capacity(entries.len());
    let (mut rank, mut group) = (0, 0);
    for entry in entries {
        match slot(&entry) {
            Slot::Separator => {
                group += 1;
                continue;
            }
            Slot::Key(key) => {
                if let Some(r) = ranks.of(key) {
                    rank = u16::from(r);
                }
            }
        }
        placed.push((rank, placed.len(), group, entry));
    }
    // Stable: the rows of one entry, and the ones following it, stay together and in order.
    placed.sort_by_key(|(rank, ..)| *rank);
    let rows: Vec<usize> = placed.iter().map(|(_, row, ..)| *row).collect();
    let kept = longest_rising(&rows);
    let mut groups: Vec<usize> = placed.iter().map(|(_, _, group, _)| *group).collect();
    let first_kept = kept.iter().position(|k| *k).map(|at| groups[at]);
    for ix in 0..groups.len() {
        if !kept[ix] {
            groups[ix] = match ix.checked_sub(1) {
                Some(prev) => groups[prev],
                None => first_kept.unwrap_or(groups[ix]),
            };
        }
    }
    let mut out = Vec::with_capacity(placed.len() * 2);
    let mut last = None;
    for ((.., entry), group) in placed.into_iter().zip(groups) {
        if last.is_some_and(|l| l != group) {
            out.push(separator());
        }
        last = Some(group);
        out.push(entry);
    }
    out
}

/// Which of `rows` make up a longest rising run (not necessarily adjacent): the entries that
/// didn't move.
fn longest_rising(rows: &[usize]) -> Vec<bool> {
    let mut len = vec![1_usize; rows.len()];
    let mut prev: Vec<Option<usize>> = vec![None; rows.len()];
    for at in 0..rows.len() {
        if let Some(best) = (0..at)
            .filter(|&before| rows[before] < rows[at])
            .max_by_key(|&before| len[before])
        {
            len[at] = len[best] + 1;
            prev[at] = Some(best);
        }
    }
    let mut kept = vec![false; rows.len()];
    let mut at = (0..rows.len()).max_by_key(|&ix| len[ix]);
    while let Some(ix) = at {
        kept[ix] = true;
        at = prev[ix];
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, Slot, arrange, ranks_of, resolve};

    fn keys(order: &[&str]) -> Vec<String> {
        order.iter().map(ToString::to_string).collect()
    }

    /// `DEFAULT` with the entry at `from` moved to `to`, as 0.13 stored it.
    fn moved(from: usize, to: usize) -> Vec<&'static str> {
        let mut order = DEFAULT.to_vec();
        let key = order.remove(from);
        order.insert(to, key);
        order
    }

    #[test]
    fn stored_orders_load_leniently() {
        assert_eq!(resolve(&[]), DEFAULT);
        // Unknown and repeated keys are dropped; missing ones go after their built-in neighbor.
        let order = resolve(&keys(&["properties", "bogus", "open", "properties"]));
        assert_eq!(
            &order[..4],
            ["properties", "more_options", "open", "new_tab"]
        );
        assert_eq!(order.len(), DEFAULT.len());
        assert_eq!(order.last(), Some(&"reveal"));
        assert_eq!(ranks_of(&DEFAULT), None, "the built-in order");
        assert!(ranks_of(&moved(18, 0)).is_some());
    }

    /// A row's label and key (`"-"`: a separator).
    type Row = (&'static str, &'static str);

    fn slot(row: &Row) -> Slot {
        match row.1 {
            "-" => Slot::Separator,
            key => Slot::Key(key),
        }
    }

    #[test]
    fn a_moved_entry_joins_the_group_it_lands_in() {
        // Copy path dragged right under Open: it joins Open's group; its own keeps its separator.
        let rows: [Row; 9] = [
            ("Open", "open"),
            ("New tab", "new_tab"),
            ("—", "-"),
            ("New", "new"),
            ("—", "-"),
            ("Copy path", "copy_path"),
            ("Properties", "properties"),
            ("—", "-"),
            ("More options", "more_options"),
        ];
        let ranks = ranks_of(&moved(15, 1)).expect("a custom order");
        let arranged: Vec<&str> = arrange(rows.to_vec(), ranks, slot, || ("—", "-"))
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        assert_eq!(
            arranged,
            [
                "Open",
                "Copy path",
                "New tab",
                "—",
                "New",
                "—",
                "Properties",
                "—",
                "More options"
            ]
        );
    }
}
