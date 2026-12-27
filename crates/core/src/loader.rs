// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Background load queue that favors visible items (shared by thumbnails and system icons).
//!
//! - Each frame the UI calls [`Loader::set_wanted`] with what it needs, in priority order
//!   (visible first). Requests no longer wanted are dropped from the queue, so we never
//!   decode images that have scrolled away.
//! - Several workers, so one stuck item (e.g. a file on a dead drive) doesn't block the rest.
//! - Items in progress are not queued again. `work` delivers results itself (usually a channel).
//! - Items done but not yet received by the UI are not queued again either; the UI calls
//!   [`Loader::acknowledge`] once it takes them. Otherwise a wanted-list change in between
//!   would do the same item twice.
//! - Workers start when there is work and end after [`IDLE_EXIT`] without any, so a loader with
//!   nothing to do (no window open, a folder without pictures) holds no threads (#658).
//! - Work that takes long (a big file read over the network) may ask, as it goes, whether its item
//!   is still wanted ([`Loader::cancellable`]), and stop once it scrolled away.

use parking_lot::{Condvar, Mutex};
use std::collections::{HashSet, VecDeque};
use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

/// How long a worker waits for work before it ends. Starting it again costs tens of microseconds,
/// once, when work comes after such a pause.
pub const IDLE_EXIT: Duration = Duration::from_secs(30);

struct State<K> {
    queue: VecDeque<K>,
    wanted: HashSet<K>,
    in_flight: HashSet<K>,
    /// Done, waiting for the UI to take it.
    delivered: HashSet<K>,
    /// In flight, and the UI already took its result.
    taken_early: HashSet<K>,
    /// Workers running, busy or waiting.
    workers: usize,
    /// Workers waiting for work.
    idle: usize,
    shutdown: bool,
}

/// What a loader runs for each item: the item, and what tells whether it is still wanted.
type Work<K> = Box<dyn Fn(&K, &dyn Fn() -> bool) + Send + Sync>;

struct Shared<K> {
    state: Mutex<State<K>>,
    ready: Condvar,
    name: String,
    max_workers: usize,
    idle_exit: Duration,
    /// The item, and what tells whether it is still wanted.
    work: Work<K>,
}

impl<K: Eq + Hash> Shared<K> {
    /// Whether `key` is still wanted: the UI's last [`Loader::set_wanted`] has it, and the loader
    /// wasn't dropped.
    fn still_wanted(&self, key: &K) -> bool {
        let state = self.state.lock();
        !state.shutdown && state.wanted.contains(key)
    }
}

/// Priority load queue served by a pool of worker threads; dropping it stops the workers.
pub struct Loader<K> {
    shared: Arc<Shared<K>>,
}

impl<K> Loader<K>
where
    K: Clone + Eq + Hash + Send + 'static,
{
    /// Up to `threads` workers, started as work comes. `work` runs on a background thread and may
    /// block.
    pub fn new(name: &str, threads: usize, work: impl Fn(&K) + Send + Sync + 'static) -> Self {
        Self::with_idle_exit(name, threads, IDLE_EXIT, work)
    }

    /// [`Loader::new`] whose workers end after `idle_exit` without work.
    pub fn with_idle_exit(
        name: &str,
        threads: usize,
        idle_exit: Duration,
        work: impl Fn(&K) + Send + Sync + 'static,
    ) -> Self {
        Self::build(
            name,
            threads,
            idle_exit,
            Box::new(move |key: &K, _: &dyn Fn() -> bool| work(key)),
        )
    }

    /// [`Loader::new`] whose `work` is also given what tells whether its item is still wanted: a
    /// long piece of work asks it as it goes and stops once the UI no longer wants the item (it
    /// scrolled away, its folder was left, its window closed), instead of holding a thread for
    /// nothing. Cheap to ask: a lock and a set lookup.
    pub fn cancellable(
        name: &str,
        threads: usize,
        work: impl Fn(&K, &dyn Fn() -> bool) + Send + Sync + 'static,
    ) -> Self {
        Self::build(name, threads, IDLE_EXIT, Box::new(work))
    }

    fn build(name: &str, threads: usize, idle_exit: Duration, work: Work<K>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                wanted: HashSet::new(),
                in_flight: HashSet::new(),
                delivered: HashSet::new(),
                taken_early: HashSet::new(),
                workers: 0,
                idle: 0,
                shutdown: false,
            }),
            ready: Condvar::new(),
            name: name.to_owned(),
            max_workers: threads.max(1),
            idle_exit,
            work,
        });
        Self { shared }
    }

    /// Replaces the wanted items (in priority order). Returns immediately.
    pub fn set_wanted(&self, keys: Vec<K>) {
        let mut state = self.shared.state.lock();
        state.wanted = keys.iter().cloned().collect();
        let queue: VecDeque<K> = keys
            .into_iter()
            .filter(|k| !state.in_flight.contains(k) && !state.delivered.contains(k))
            .collect();
        state.queue = queue;
        // Workers for the items no waiting worker will take, up to the limit. They count as
        // running from here, so the next call doesn't start them again.
        let missing = state
            .queue
            .len()
            .saturating_sub(state.idle)
            .min(self.shared.max_workers.saturating_sub(state.workers));
        let first = state.workers;
        state.workers += missing;
        drop(state);
        self.shared.ready.notify_all();
        for index in first..first + missing {
            let shared = Arc::clone(&self.shared);
            let spawned = std::thread::Builder::new()
                .name(format!("{}-{index}", self.shared.name))
                .spawn(move || worker(&shared));
            if let Err(err) = spawned {
                self.shared.state.lock().workers -= 1;
                log::error!("failed to spawn {} worker thread: {err}", self.shared.name);
            }
        }
    }

    /// The UI took the result for `key`; wanting it again later (e.g. after cache eviction) redoes
    /// it.
    pub fn acknowledge(&self, key: &K) {
        let mut state = self.shared.state.lock();
        state.delivered.remove(key);
        // `work` sends its result before it returns, so this can come first (#1638): remember it,
        // or the worker would mark the item delivered afterwards and it would never load again.
        if state.in_flight.contains(key) {
            state.taken_early.insert(key.clone());
        }
    }

    /// Number of queued items not yet started.
    pub fn queued(&self) -> usize {
        self.shared.state.lock().queue.len()
    }

    /// Worker threads running now, busy or waiting for work.
    pub fn workers(&self) -> usize {
        self.shared.state.lock().workers
    }

    /// The most worker threads this loader runs at once.
    pub fn threads(&self) -> usize {
        self.shared.max_workers
    }

    /// The items a worker is at now (not the queued ones, nor the ones done and not taken yet): a
    /// read on a server that doesn't answer stays here as long as it hangs, though nothing wants
    /// the item anymore. Not the ones whose result the UI took already ([`Loader::acknowledge`]):
    /// their work only has to return, so the UI may count their place free as soon as it has the
    /// result, without waiting for that.
    pub fn in_flight(&self) -> Vec<K> {
        let state = self.shared.state.lock();
        state
            .in_flight
            .iter()
            .filter(|key| !state.taken_early.contains(*key))
            .cloned()
            .collect()
    }
}

impl<K> Drop for Loader<K> {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock();
        state.shutdown = true;
        state.queue.clear();
        drop(state);
        // No join: a stuck worker must not make drop hang too. Workers exit after their current
        // item.
        self.shared.ready.notify_all();
    }
}

fn worker<K: Clone + Eq + Hash>(shared: &Shared<K>) {
    loop {
        let key = {
            let mut state = shared.state.lock();
            loop {
                if state.shutdown {
                    state.workers -= 1;
                    drop(state);
                    return;
                }
                if let Some(key) = state.queue.pop_front() {
                    if state.wanted.contains(&key)
                        && !state.in_flight.contains(&key)
                        && !state.delivered.contains(&key)
                    {
                        state.in_flight.insert(key.clone());
                        drop(state);
                        break key;
                    }
                    continue;
                }
                state.idle += 1;
                let waited = shared.ready.wait_for(&mut state, shared.idle_exit);
                state.idle -= 1;
                // Nothing came: end. Work queued just as the wait ran out is taken first.
                if waited.timed_out() && state.queue.is_empty() {
                    state.workers -= 1;
                    drop(state);
                    return;
                }
            }
        };
        // A panic in `work` fails only this item; the thread survives.
        let still_wanted = || shared.still_wanted(&key);
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (shared.work)(&key, &still_wanted);
        }))
        .is_ok();
        let mut state = shared.state.lock();
        state.in_flight.remove(&key);
        // The UI may have taken the result before `work` returned; nothing is left to wait for.
        let taken = state.taken_early.remove(&key);
        if ok && !taken {
            state.delivered.insert(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn recorder() -> (Arc<Mutex<Vec<u32>>>, impl Fn(&u32) + Send + Sync + 'static) {
        let done = Arc::new(Mutex::new(Vec::new()));
        let d = Arc::clone(&done);
        (done, move |k: &u32| d.lock().push(*k))
    }

    fn wait_for(pred: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred() {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn processes_in_priority_order_and_drops_unwanted() {
        // A gate keeps the single worker stuck on the first item.
        let (gate_tx, gate_rx) = flume::unbounded::<()>();
        let (done, record) = recorder();
        let loader = Loader::new("t", 1, move |k: &u32| {
            if *k == 0 {
                let _ = gate_rx.recv();
            }
            record(k);
        });
        loader.set_wanted(vec![0]);
        wait_for(|| loader.queued() == 0);
        // While stuck: want 1..=5, then scroll so only 9 and 4 remain (visible first).
        loader.set_wanted(vec![0, 1, 2, 3, 4, 5]);
        loader.set_wanted(vec![9, 4]);
        gate_tx.send(()).unwrap();
        wait_for(|| done.lock().len() == 3);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(*done.lock(), [0, 9, 4]);
    }

    #[test]
    fn hung_item_does_not_block_other_workers() {
        let (_gate_tx, gate_rx) = flume::unbounded::<()>();
        let (done, record) = recorder();
        let loader = Loader::new("t", 2, move |k: &u32| {
            if *k == 666 {
                let _ = gate_rx.recv(); // never arrives
            }
            record(k);
        });
        loader.set_wanted(vec![666, 1, 2, 3]);
        wait_for(|| done.lock().len() == 3);
        // The stuck item is still in progress and is not queued again.
        loader.set_wanted(vec![666, 4]);
        wait_for(|| done.lock().len() == 4);
        assert_eq!(loader.queued(), 0);
    }

    /// An item nothing wants anymore but whose work hangs is still told to be in flight, until it
    /// comes back.
    #[test]
    fn a_hung_item_stays_in_flight_after_it_is_dropped() {
        let (gate_tx, gate_rx) = flume::unbounded::<()>();
        let loader = Loader::new("t", 1, move |k: &u32| {
            if *k == 1 {
                let _ = gate_rx.recv();
            }
        });
        assert!(loader.in_flight().is_empty());
        loader.set_wanted(vec![1, 2]);
        wait_for(|| loader.in_flight() == [1]);
        loader.set_wanted(vec![3]);
        assert_eq!(loader.in_flight(), [1], "scrolled away, still hung");
        gate_tx.send(()).unwrap();
        wait_for(|| loader.in_flight().is_empty());
    }

    /// Work that asks whether its item is still wanted hears yes while the UI wants it, and no
    /// once the UI wants other items: a long read stops there instead of going on for nothing.
    #[test]
    fn cancellable_work_hears_when_its_item_is_no_longer_wanted() {
        let (step_tx, step_rx) = flume::unbounded::<()>();
        let (seen_tx, seen_rx) = flume::unbounded::<bool>();
        let loader = Loader::cancellable("t", 1, move |k: &u32, wanted: &dyn Fn() -> bool| {
            if *k != 1 {
                return;
            }
            // Two looks, each when the test says.
            for _ in 0..2 {
                let _ = step_rx.recv();
                let _ = seen_tx.send(wanted());
            }
        });
        loader.set_wanted(vec![1]);
        step_tx.send(()).unwrap();
        assert!(seen_rx.recv().unwrap(), "wanted while the UI asks for it");
        loader.set_wanted(vec![2]);
        step_tx.send(()).unwrap();
        assert!(
            !seen_rx.recv().unwrap(),
            "no longer wanted once it scrolled away"
        );
    }

    /// Once the UI took an item's result, the item no longer counts as under way, though its
    /// work still has to return: what waits for its place may go at once.
    #[test]
    fn a_taken_result_is_not_in_flight() {
        let (sent_tx, sent_rx) = flume::unbounded::<()>();
        let (release_tx, release_rx) = flume::unbounded::<()>();
        let loader = Loader::new("t", 1, move |_: &u32| {
            let _ = sent_tx.send(());
            let _ = release_rx.recv();
        });
        loader.set_wanted(vec![1]);
        sent_rx.recv().unwrap();
        assert_eq!(loader.in_flight(), [1], "under way, result not taken");
        loader.acknowledge(&1);
        assert!(loader.in_flight().is_empty(), "taken: its place is free");
        release_tx.send(()).unwrap();
    }

    #[test]
    fn delivered_items_wait_for_acknowledge() {
        let (done, record) = recorder();
        let loader = Loader::new("t", 1, record);
        loader.set_wanted(vec![7]);
        wait_for(|| done.lock().len() == 1);
        // Result not taken yet: wanting it again does not redo it.
        loader.set_wanted(vec![8, 7]);
        wait_for(|| done.lock().len() == 2);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(*done.lock(), [7, 8]);
        // After acknowledging (e.g. evicted from cache), wanting it again redoes it.
        loader.acknowledge(&7);
        loader.set_wanted(vec![7]);
        wait_for(|| done.lock().len() == 3);
    }

    /// #1638: `work` hands its result to the UI before it returns, so the UI can acknowledge
    /// while the item is still in flight. Wanting it again afterwards must load it again.
    #[test]
    fn acknowledge_before_work_returns_does_not_block_a_reload() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (sent_tx, sent_rx) = flume::unbounded::<()>();
        let (release_tx, release_rx) = flume::unbounded::<()>();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let loader = Loader::new("t", 1, move |_: &u32| {
            // The result is out; the first run then waits before it returns.
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            let _ = sent_tx.send(());
            if first {
                let _ = release_rx.recv();
            }
        });
        loader.set_wanted(vec![1]);
        sent_rx.recv().unwrap();
        // The UI takes the result while `work` has not returned.
        loader.acknowledge(&1);
        release_tx.send(()).unwrap();
        wait_for(|| loader.shared.state.lock().in_flight.is_empty());
        // Evicted, wanted again: it has to be loaded again.
        loader.set_wanted(vec![1]);
        let again = sent_rx.recv_timeout(Duration::from_secs(1));
        assert!(again.is_ok(), "acknowledged item was never loaded again");
    }

    #[test]
    fn panicking_work_only_fails_that_item() {
        let (done, record) = recorder();
        let loader = Loader::new("t", 1, move |k: &u32| {
            assert!(*k != 1, "broken image");
            record(k);
        });
        loader.set_wanted(vec![1, 2]);
        wait_for(|| done.lock().len() == 1);
        assert_eq!(*done.lock(), [2]);
    }

    /// #658: no thread before there is work, no more than the work needs, none once it has been
    /// idle a while, and work after that pause is still done.
    #[test]
    fn workers_start_with_work_and_end_when_idle() {
        let (done, record) = recorder();
        let loader = Loader::with_idle_exit("t", 3, Duration::from_millis(300), record);
        assert_eq!(loader.workers(), 0);
        loader.set_wanted(vec![1]);
        assert_eq!(loader.workers(), 1, "one item needs one worker");
        wait_for(|| done.lock().len() == 1);
        wait_for(|| loader.workers() == 0);

        loader.set_wanted(vec![2, 3, 4, 5]);
        assert_eq!(loader.workers(), 3, "never more than the limit");
        wait_for(|| done.lock().len() == 5);
        wait_for(|| loader.workers() == 0);
        let mut done = done.lock().clone();
        done.sort_unstable();
        assert_eq!(done, [1, 2, 3, 4, 5]);
    }

    /// A worker waiting for work takes new items instead of another one starting.
    #[test]
    fn a_waiting_worker_takes_new_work() {
        let (done, record) = recorder();
        let loader = Loader::with_idle_exit("t", 3, Duration::from_secs(30), record);
        loader.set_wanted(vec![1]);
        wait_for(|| done.lock().len() == 1);
        wait_for(|| loader.shared.state.lock().idle == 1);
        loader.set_wanted(vec![2]);
        wait_for(|| done.lock().len() == 2);
        assert_eq!(loader.workers(), 1);
    }
}
