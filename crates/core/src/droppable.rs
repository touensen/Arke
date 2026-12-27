// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The one place that knows every cache that can be thrown away and rebuilt.
//!
//! When the last window closes, or the system runs short of memory, the app drops them all with
//! [`drop_all`]. A cache joins by registering itself where it is made ([`register`], or
//! [`Instances`] for one that every tab owns a copy of), so a new cache cannot be left out by
//! forgetting a list somewhere else: whoever adds a cache adds the line that makes it droppable
//! next to it.
//!
//! These closures run on any thread and need nothing but the cache. A cache that is dropped
//! through the UI (images that also sit in the windows' GPU memory) is registered with the app's
//! own registry (`crates/app/src/droppable.rs`), which calls [`drop_all`] as well, so a caller
//! asks one place.
//!
//! A cache dropped here must come back by itself: the next reader finds it empty and fills it
//! again from disk or the network, as it did the first time.

use std::sync::{Arc, Once, Weak};

use parking_lot::Mutex;

type Dropper = Arc<dyn Fn() + Send + Sync>;

/// Every registered cache: its name for the log, and what empties it.
static REGISTERED: Mutex<Vec<(&'static str, Dropper)>> = Mutex::new(Vec::new());

/// Makes the cache `name` droppable: [`drop_all`] calls `drop`. For the life of the process.
pub fn register(name: &'static str, drop: impl Fn() + Send + Sync + 'static) {
    REGISTERED.lock().push((name, Arc::new(drop)));
}

/// Empties every registered cache. The names of the ones that were emptied, in the order they
/// registered (for the log).
pub fn drop_all() -> Vec<&'static str> {
    // Cloned out first, so a cache's own drop may register another without waiting on this lock.
    let all: Vec<(&'static str, Dropper)> = REGISTERED
        .lock()
        .iter()
        .map(|(name, drop)| (*name, Arc::clone(drop)))
        .collect();
    for (_, drop) in &all {
        drop();
    }
    all.into_iter().map(|(name, _)| name).collect()
}

/// Names of the registered caches (tests).
pub fn names() -> Vec<&'static str> {
    REGISTERED.lock().iter().map(|(name, _)| *name).collect()
}

/// A kind of cache of which each tab, window or service owns one: all the ones alive are dropped
/// together, and each is forgotten when its owner is.
///
/// Declare it as a `static` next to the cache, and [`Self::add`] each one when it is made.
pub struct Instances<T: 'static> {
    name: &'static str,
    drop: fn(&T),
    live: Mutex<Vec<Weak<T>>>,
    registered: Once,
}

impl<T: Send + Sync + 'static> Instances<T> {
    /// A kind of cache called `name` that `drop` empties.
    pub const fn new(name: &'static str, drop: fn(&T)) -> Self {
        Self {
            name,
            drop,
            live: Mutex::new(Vec::new()),
            registered: Once::new(),
        }
    }

    /// Takes `instance` in: it is dropped with the rest until its owner lets go of it.
    pub fn add(&'static self, instance: &Arc<T>) {
        self.registered
            .call_once(|| register(self.name, move || self.drop_each()));
        let mut live = self.live.lock();
        live.retain(|weak| weak.strong_count() > 0);
        live.push(Arc::downgrade(instance));
    }

    /// Empties every instance still alive.
    fn drop_each(&self) {
        let alive: Vec<Arc<T>> = self.live.lock().iter().filter_map(Weak::upgrade).collect();
        for instance in alive {
            (self.drop)(&instance);
        }
    }

    /// How many instances are alive (tests).
    pub fn alive(&self) -> usize {
        self.live
            .lock()
            .iter()
            .filter(|weak| weak.strong_count() > 0)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn dropping_all_empties_every_registered_cache() {
        static ONE: AtomicUsize = AtomicUsize::new(0);
        static TWO: AtomicUsize = AtomicUsize::new(0);
        register("test one", || {
            ONE.fetch_add(1, Ordering::SeqCst);
        });
        register("test two", || {
            TWO.fetch_add(1, Ordering::SeqCst);
        });

        let dropped = drop_all();

        assert!(dropped.contains(&"test one") && dropped.contains(&"test two"));
        assert_eq!(ONE.load(Ordering::SeqCst), 1);
        assert_eq!(TWO.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn every_live_instance_is_dropped_and_a_dead_one_is_forgotten() {
        static KIND: Instances<Mutex<Vec<u8>>> =
            Instances::new("test instances", |cache| cache.lock().clear());
        let first = Arc::new(Mutex::new(vec![1, 2, 3]));
        let second = Arc::new(Mutex::new(vec![4]));
        KIND.add(&first);
        KIND.add(&second);
        assert!(names().contains(&"test instances"));

        drop(second);
        let dropped = drop_all();

        assert!(dropped.contains(&"test instances"));
        assert!(first.lock().is_empty());
        let third = Arc::new(Mutex::new(vec![5]));
        KIND.add(&third);
        assert_eq!(KIND.alive(), 2);
    }
}
