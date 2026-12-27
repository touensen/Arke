// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the system has registered for a file type, asked while the window draws: the answer is no
//! until a thread of its own has looked it up, once per extension, and the windows then draw again.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};

use parking_lot::Mutex;

/// The registered icon is the file itself, so no icon stands for the type.
pub(crate) static OWN_ICON: TypeFact = TypeFact::new("own-icon-types");
/// The system makes pictures of such files (a thumbnail provider).
pub(crate) static THUMBNAILS: TypeFact = TypeFact::new("thumbnail-types");
/// Files dropped on such a file run it with them, as a script the system has a program for (#1268,
/// #2057).
pub(crate) static TAKES_FILES: TypeFact = TypeFact::new("drop-types");

/// Something that is so or not for each file type.
pub(crate) struct TypeFact {
    /// The name of the thread that looks it up.
    name: &'static str,
    state: LazyLock<Mutex<State>>,
    source: OnceLock<Source>,
    ask: OnceLock<flume::Sender<String>>,
}

type Source = Box<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Default)]
struct State {
    known: HashMap<String, bool>,
    asked: HashSet<String>,
}

impl TypeFact {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            state: LazyLock::new(Mutex::default),
            source: OnceLock::new(),
            ask: OnceLock::new(),
        }
    }

    /// Whether it is so for files of type `ext` (no dot, lowercase), as far as is known.
    pub(crate) fn of(&self, ext: &str) -> bool {
        let mut state = self.state.lock();
        if let Some(&known) = state.known.get(ext) {
            return known;
        }
        if let Some(ask) = self.ask.get()
            && state.asked.insert(ext.to_owned())
        {
            let _ = ask.send(ext.to_owned());
        }
        drop(state);
        false
    }

    /// [`Self::of`] for a background thread, which looks it up itself when it isn't known yet.
    pub(crate) fn look_up(&self, ext: &str) -> bool {
        let known = self.state.lock().known.get(ext).copied();
        known.unwrap_or_else(|| {
            let is_so = self.source.get().is_some_and(|source| source(ext));
            self.state.lock().known.insert(ext.to_owned(), is_so);
            is_so
        })
    }

    /// Starts the thread that looks it up with `source`. `changed` runs when it turns out to be so
    /// for a type, so the windows draw what that changes. Only the first call counts.
    pub(crate) fn start(
        &'static self,
        source: impl Fn(&str) -> bool + Send + Sync + 'static,
        changed: impl Fn() + Send + 'static,
    ) {
        if self.source.set(Box::new(source)).is_err() {
            return;
        }
        let (tx, rx) = flume::unbounded::<String>();
        let _ = self.ask.set(tx);
        let spawned = std::thread::Builder::new()
            .name(self.name.into())
            .spawn(move || {
                while let Ok(ext) = rx.recv() {
                    if self.look_up(&ext) {
                        changed();
                    }
                }
            });
        if let Err(e) = spawned {
            log::warn!("thread {}: {e}", self.name);
        }
    }
}
