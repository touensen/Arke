// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Thumbnails of online-only cloud files ([`MediaKind::Cloud`], #1317, #1626).
//!
//! A sync client that makes them from its server has none to give when a file is first asked
//! about: it says one is on its way, and fetches it meanwhile, in about a second on a fast
//! connection and much longer on a slow one. So the file is asked about again, sooner at first and
//! then less and less often ([`next_try`]), for as long as it is on screen: each time through the
//! loader's queue, so no thread waits and a file scrolled away isn't asked about. Until then it
//! shows its type's icon, as any picture not loaded yet.
//!
//! One that gets none is set aside for [`ASIDE`], not for good: the client may have been offline,
//! or Windows' thumbnail cache gets one as File Explorer shows the file.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arke_core::loader::Loader;
use arke_core::once::Seen;
use arke_core::thumb_cache::ThumbKey;
use parking_lot::Mutex;

use super::{MediaEvent, MediaKey, thumb_cache};
use crate::explorer::Services;
use crate::shell::CloudThumb;

/// How long a thumbnail on its way is asked for before the file is set aside.
const GIVE_UP: Duration = Duration::from_secs(120);
/// With a smaller picture at hand, how long the one of the right size is waited for.
const TAKE_SMALLER: Duration = Duration::from_secs(5);
/// How long a file without one isn't asked about.
const ASIDE: Duration = Duration::from_secs(600);
/// Not asked about for this long (scrolled away), a file's wait starts over.
const FORGET: Duration = Duration::from_secs(60);
/// A wait longer than this is worth a line in the log.
const SLOW: Duration = Duration::from_secs(2);

/// The files found to have no thumbnail without downloading them, and until when they aren't asked
/// about: their type's icon shows instead. Not "no preview" for good: once downloaded they are read
/// as any file.
static NONE_UNTIL: LazyLock<Mutex<HashMap<ThumbKey, Instant>>> = LazyLock::new(Mutex::default);

/// Whether this file was found to have none a short while ago.
pub(super) fn has_none(key: &ThumbKey) -> bool {
    NONE_UNTIL
        .lock()
        .get(key)
        .is_some_and(|until| Instant::now() < *until)
}

/// A thumbnail on its way.
struct Wait {
    since: Instant,
    last: Instant,
    tries: u32,
}

/// When to ask again about a thumbnail asked for since `waited`: after half as long again, so a
/// quick one shows soon and a slow one costs few requests.
fn next_try(waited: Duration) -> Duration {
    (waited / 2).clamp(Duration::from_millis(400), Duration::from_secs(15))
}

/// The loader of cloud thumbnails. One at a time, in a thumbnail host of their own: a client that
/// hangs holds up neither the videos on the disk nor anything but the other cloud files.
pub(super) fn loader(services: &Services, tx: &flume::Sender<MediaEvent>) -> Loader<MediaKey> {
    let shell = std::sync::Arc::clone(&services.shell);
    let tx = tx.clone();
    let waits: Mutex<HashMap<MediaKey, Wait>> = Mutex::default();
    Loader::new("cloud-thumbnail", 1, move |key: &MediaKey| {
        let mut asked = None;
        let cached = thumb_cache().load(&key.thumb_key(), || {
            let answer = shell.cloud_thumbnail(&key.path, key.px.max(1));
            // Only the one of the right size is kept for the next run.
            let whole = match &answer {
                Ok(answer) if !answer.pending => answer.picture.clone(),
                _ => None,
            };
            asked = Some(answer);
            whole
        });
        let answer = match asked {
            // It was in Arke's own cache.
            None => CloudThumb::from(cached),
            Some(Ok(answer)) => answer,
            Some(Err(_)) => {
                let _ = tx.send(MediaEvent::Unavailable(key.clone()));
                return;
            }
        };
        let now = Instant::now();
        let mut waits = waits.lock();
        waits.retain(|other, wait| other == key || now - wait.last < FORGET);
        let wait = waits.entry(key.clone()).or_insert(Wait {
            since: now,
            last: now,
            tries: 0,
        });
        if now - wait.last >= FORGET {
            (wait.since, wait.tries) = (now, 0);
        }
        wait.last = now;
        wait.tries += 1;
        let (waited, tries) = (now - wait.since, wait.tries);
        let patience = if answer.picture.is_some() {
            TAKE_SMALLER
        } else {
            GIVE_UP
        };
        if answer.pending && waited < patience {
            let _ = tx.send(MediaEvent::Later(key.clone(), next_try(waited)));
            return;
        }
        waits.remove(key);
        drop(waits);
        if answer.picture.is_some() {
            note_slow(waited, tries);
        } else {
            let until = now + ASIDE;
            let mut none = NONE_UNTIL.lock();
            none.retain(|_, until| now < *until);
            none.insert(key.thumb_key(), until);
            drop(none);
            note_none(key, waited, tries, answer.why.as_deref());
        }
        let _ = tx.send(MediaEvent::Loaded(key.clone(), answer.picture));
    })
}

/// Logs a wait much longer than any before it in this run.
fn note_slow(waited: Duration, tries: u32) {
    static LONGEST: AtomicU64 = AtomicU64::new(0);
    let ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
    if waited > SLOW && ms > LONGEST.load(Ordering::Relaxed).saturating_mul(2) {
        LONGEST.store(ms, Ordering::Relaxed);
        log::info!("cloud thumbnail: one came after {ms} ms, asked for {tries} times");
    }
}

/// Logs a file set aside, once per run for each reason.
fn note_none(key: &MediaKey, waited: Duration, tries: u32, why: Option<&str>) {
    static LOGGED: Seen = Seen::new();
    let why = why.unwrap_or("no answer (stalled or crashed)");
    if LOGGED.first(why) {
        log::info!(
            "cloud thumbnail: none for {} after {} ms, asked for {tries} times: {why}; asked for \
             again in {} minutes",
            key.path.display(),
            waited.as_millis(),
            ASIDE.as_secs() / 60
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asked often at first, then less and less: a slow connection gets its time without being
    /// asked hundreds of times.
    #[test]
    fn a_thumbnail_on_its_way_is_asked_for_less_and_less_often() {
        let (mut at, mut tries) = (Duration::ZERO, 1);
        let mut within_two_seconds = 0;
        while at < GIVE_UP {
            let step = next_try(at);
            assert!(step >= Duration::from_millis(400) && step <= Duration::from_secs(15));
            at += step;
            tries += 1;
            within_two_seconds += u32::from(at <= Duration::from_secs(2));
        }
        assert!(within_two_seconds >= 3, "{within_two_seconds}");
        assert!(tries < 25, "{tries}");
    }
}
