// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A map that keeps what was used lately and lets the rest go, for answers that can be worked
//! out again.
//!
//! Emptying a full cache also drops what is on screen, which is then all worked out again in one
//! frame. This one is two maps: when the newer is full, the older goes and the newer takes its
//! place. What is used moves to the newer one, so it stays, and nothing is counted or sorted.

use std::borrow::Borrow;
use std::hash::Hash;

use hashbrown::HashMap;

/// See the module docs.
#[derive(Debug)]
pub struct Recent<K, V> {
    newer: HashMap<K, V>,
    older: HashMap<K, V>,
    /// How many the newer map takes; both together hold at most twice that.
    room: usize,
}

impl<K: Eq + Hash, V> Recent<K, V> {
    /// Keeps the last `room` used, and up to as many before them.
    pub fn new(room: usize) -> Self {
        Self {
            newer: HashMap::new(),
            older: HashMap::new(),
            room: room.max(1),
        }
    }

    /// The value of `key`, which counts as used.
    pub fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        if !self.newer.contains_key(key)
            && let Some((key, value)) = self.older.remove_entry(key)
        {
            // Not counted against the room: it was held already, and nothing may go while the
            // caller has a reference.
            self.newer.insert(key, value);
        }
        self.newer.get(key)
    }

    /// The value of `key`, for a caller that only looks.
    pub fn peek<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.newer.get(key).or_else(|| self.older.get(key))
    }

    /// Whether `key` has a value; doesn't count as used.
    pub fn contains<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.peek(key).is_some()
    }

    /// Keeps `value` for `key`.
    pub fn insert(&mut self, key: K, value: V) {
        drop(self.exchange(key, value));
    }

    /// [`Self::insert`], returning what had to go for it, for values that must be released (a
    /// picture in GPU memory).
    pub fn exchange(&mut self, key: K, value: V) -> impl Iterator<Item = V> + use<K, V> {
        let replaced = self.older.remove(&key);
        let mut gone = HashMap::new();
        if self.newer.len() >= self.room && !self.newer.contains_key(&key) {
            gone = std::mem::replace(&mut self.older, std::mem::take(&mut self.newer));
        }
        let replaced = self.newer.insert(key, value).or(replaced);
        gone.into_values().chain(replaced)
    }

    /// Forgets `key`.
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.newer.remove(key).or_else(|| self.older.remove(key))
    }

    /// Forgets what `keep` says no to.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.newer.retain(&mut keep);
        self.older.retain(keep);
    }

    /// Forgets everything and gives its memory back.
    pub fn clear(&mut self) {
        self.newer = HashMap::new();
        self.older = HashMap::new();
    }

    /// Takes everything out, for values that must be released.
    pub fn drain(&mut self) -> impl Iterator<Item = V> + use<K, V> {
        let older = std::mem::take(&mut self.older);
        std::mem::take(&mut self.newer)
            .into_values()
            .chain(older.into_values())
    }

    /// How many are held.
    pub fn len(&self) -> usize {
        self.newer.len() + self.older.len()
    }

    /// Nothing is held.
    pub fn is_empty(&self) -> bool {
        self.newer.is_empty() && self.older.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_used_stays_and_the_rest_goes() {
        let mut kept = Recent::new(4);
        assert_eq!(kept.exchange(0, "zero").count(), 0);
        for n in 1..100 {
            assert_eq!(kept.get(&0), Some(&"zero"), "after {n}");
            kept.insert(n, "other");
            assert!(kept.len() <= 9, "{} held", kept.len());
        }
        assert!(kept.contains(&99) && !kept.contains(&1));
    }

    #[test]
    fn every_value_comes_out_once() {
        let mut kept = Recent::new(2);
        let mut out = Vec::new();
        for n in 0..10 {
            out.extend(kept.exchange(n, n));
        }
        out.extend(kept.exchange(9, 100));
        out.extend(kept.drain());
        out.sort_unstable();
        assert_eq!(out, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 100]);
        assert!(kept.is_empty());
    }

    #[test]
    fn a_new_value_replaces_an_older_one() {
        let mut kept = Recent::new(1);
        kept.insert("a", 1);
        kept.insert("b", 2);
        assert_eq!(kept.exchange("a", 3).collect::<Vec<_>>(), [1]);
        assert_eq!(kept.peek("a"), Some(&3));
        assert_eq!(kept.remove("a"), Some(3));
        assert_eq!(kept.peek("a"), None);
        kept.retain(|key, _| *key != "b");
        assert!(kept.is_empty());
        kept.insert("c", 4);
        kept.clear();
        assert_eq!(kept.len(), 0);
    }
}
