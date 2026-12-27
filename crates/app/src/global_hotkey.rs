// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The one key that works in every program (#293): Settings › Keyboard shortcuts › "Bring Arke
//! forward and search this PC". No key is bound by default; once the user records one, it is
//! registered with the system, and pressing it brings Arke forward with the cursor in "Search
//! this PC" (or opens a window for it when Arke runs in the background with none).
//!
//! The key is stored like every shortcut (`Settings::shortcuts`, command
//! [`COMMAND_ID`]); `commands.rs` doesn't bind it in the key map, since it isn't for Arke's own
//! windows. This module keeps the registration in step with the setting, and remembers why a key
//! could not be registered for the settings row to say so.
//!
//! The system part (`platform/hotkey.rs`) sleeps until the key is pressed, so an unset or idle
//! hotkey costs nothing.

use std::any::Any;
use std::rc::Rc;

use gpui::{App, Entity, Global};

use crate::platform::hotkey::{Chord, HotkeyError};
use crate::settings::SettingsStore;

/// The command whose key this is (`commands.rs`).
pub(crate) const COMMAND_ID: &str = "global_search";

/// What registers a key with the system: [`SystemBackend`], or a fake in tests. The value it
/// returns gives the key back when dropped.
pub(crate) trait Backend {
    fn register(
        &self,
        chord: &Chord,
        presses: flume::Sender<()>,
    ) -> Result<Box<dyn Any>, HotkeyError>;
}

/// The operating system's global keys.
pub(crate) struct SystemBackend;

impl Backend for SystemBackend {
    #[cfg(windows)]
    fn register(
        &self,
        chord: &Chord,
        presses: flume::Sender<()>,
    ) -> Result<Box<dyn Any>, HotkeyError> {
        crate::platform::hotkey::register(chord, presses).map(|r| Box::new(r) as Box<dyn Any>)
    }

    #[cfg(not(windows))]
    fn register(&self, _: &Chord, _: flume::Sender<()>) -> Result<Box<dyn Any>, HotkeyError> {
        Err(HotkeyError::Unsupported)
    }
}

/// The key registered now (its stored spelling) and why a key that was asked for isn't. Changed
/// through `cx.global_mut`, which tells the settings page that draws it.
#[derive(Default)]
pub(crate) struct State {
    chord: Option<String>,
    registration: Option<Box<dyn Any>>,
    failed: Option<(String, HotkeyError)>,
}

impl Global for State {}

/// Why `chord` (a stored spelling) is not registered, when it was asked for and failed.
pub(crate) fn failure(chord: &str, cx: &App) -> Option<HotkeyError> {
    let state = cx.try_global::<State>()?;
    state
        .failed
        .as_ref()
        .filter(|(failed, _)| failed == chord)
        .map(|(_, err)| err.clone())
}

/// Keeps the registration in step with the shortcut setting. Each press runs `on_press`. Once
/// per process, UI thread.
pub(crate) fn follow(
    store: &Entity<SettingsStore>,
    backend: Rc<dyn Backend>,
    on_press: impl Fn(&mut App) + 'static,
    cx: &mut App,
) {
    let (tx, rx) = flume::bounded::<()>(4);
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            cx.update(&on_press);
        }
    })
    .detach();
    cx.set_global(State::default());
    // Gives the key back before Arke quits, rather than leaving it to the process's end.
    cx.on_app_quit(|cx| {
        if cx.has_global::<State>() {
            cx.global_mut::<State>().registration = None;
        }
        async {}
    })
    .detach();
    let follow_setting = move |store: &Entity<SettingsStore>, cx: &mut App| {
        sync(store, &*backend, &tx, cx);
    };
    follow_setting(store, cx);
    cx.observe(store, move |store, cx| follow_setting(&store, cx))
        .detach();
}

/// Registers, replaces or gives back the key to match the setting.
fn sync(
    store: &Entity<SettingsStore>,
    backend: &dyn Backend,
    presses: &flume::Sender<()>,
    cx: &mut App,
) {
    let wanted = store
        .read(cx)
        .settings
        .shortcuts
        .get(COMMAND_ID)
        .and_then(|keys| keys.first())
        .and_then(|key| crate::commands::canonical(key));
    let state = cx.global_mut::<State>();
    if state.chord == wanted {
        return;
    }
    // The old key goes first: the new one may be a change of its modifiers only.
    state.registration = None;
    state.failed = None;
    state.chord.clone_from(&wanted);
    let Some(wanted) = wanted else {
        return;
    };
    let result = Chord::parse(&wanted)
        .filter(Chord::has_command_modifier)
        .ok_or(HotkeyError::Unsupported)
        .and_then(|chord| backend.register(&chord, presses.clone()));
    let state = cx.global_mut::<State>();
    match result {
        Ok(registration) => {
            log::info!("global hotkey: {wanted} registered");
            state.registration = Some(registration);
        }
        Err(err) => {
            log::warn!("global hotkey: {wanted} not registered: {err}");
            state.failed = Some((wanted, err));
        }
    }
    // `global_mut` tells the settings page, which says why when the key isn't registered
    // (`redraw::Stores::HOTKEY`).
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::TestAppContext;

    use super::*;

    /// What the fake system was asked for, and the channels to send presses on.
    #[derive(Default)]
    struct Fake {
        taken: RefCell<Vec<String>>,
        live: Rc<RefCell<Vec<String>>>,
        presses: RefCell<Option<flume::Sender<()>>>,
    }

    /// Dropping it gives the fake key back.
    struct Held {
        live: Rc<RefCell<Vec<String>>>,
        key: String,
    }

    impl Drop for Held {
        fn drop(&mut self) {
            self.live.borrow_mut().retain(|k| *k != self.key);
        }
    }

    impl Backend for Rc<Fake> {
        fn register(
            &self,
            chord: &Chord,
            presses: flume::Sender<()>,
        ) -> Result<Box<dyn Any>, HotkeyError> {
            let key = format!("{}{}", u8::from(chord.ctrl), chord.key);
            if self.taken.borrow().contains(&key) {
                return Err(HotkeyError::Taken);
            }
            self.live.borrow_mut().push(key.clone());
            *self.presses.borrow_mut() = Some(presses);
            Ok(Box::new(Held {
                live: Rc::clone(&self.live),
                key,
            }))
        }
    }

    fn set_key(key: Option<&str>, cx: &mut TestAppContext) {
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(
                    |s| match key {
                        Some(key) => {
                            s.shortcuts
                                .insert(COMMAND_ID.to_owned(), vec![key.to_owned()]);
                        }
                        None => {
                            s.shortcuts.remove(COMMAND_ID);
                        }
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    fn start(cx: &mut TestAppContext) -> (Rc<Fake>, Rc<std::cell::Cell<u32>>) {
        let fake = Rc::new(Fake::default());
        let pressed = Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let store = SettingsStore::init(None, cx);
            let counted = Rc::clone(&pressed);
            follow(
                &store,
                Rc::new(Rc::clone(&fake)),
                move |_| counted.set(counted.get() + 1),
                cx,
            );
        });
        (fake, pressed)
    }

    #[gpui::test]
    fn no_key_is_registered_until_one_is_set(cx: &mut TestAppContext) {
        let (fake, _) = start(cx);
        assert!(fake.live.borrow().is_empty(), "nothing by default");
        set_key(Some("ctrl-alt-f"), cx);
        assert_eq!(*fake.live.borrow(), ["1f"]);
        // Another key replaces it, clearing gives it back.
        set_key(Some("ctrl-alt-g"), cx);
        assert_eq!(*fake.live.borrow(), ["1g"]);
        set_key(None, cx);
        assert!(fake.live.borrow().is_empty());
    }

    #[gpui::test]
    fn a_press_runs_the_handler(cx: &mut TestAppContext) {
        let (fake, pressed) = start(cx);
        set_key(Some("ctrl-alt-f"), cx);
        let sender = fake
            .presses
            .borrow()
            .clone()
            .expect("the key is registered");
        sender.send(()).unwrap();
        cx.run_until_parked();
        assert_eq!(pressed.get(), 1);
    }

    #[gpui::test]
    fn a_key_another_program_has_is_reported_and_not_kept(cx: &mut TestAppContext) {
        let (fake, _) = start(cx);
        fake.taken.borrow_mut().push("1f".to_owned());
        set_key(Some("ctrl-alt-f"), cx);
        assert!(fake.live.borrow().is_empty());
        cx.update(|cx| {
            assert_eq!(failure("ctrl-alt-f", cx), Some(HotkeyError::Taken));
            assert_eq!(failure("ctrl-alt-g", cx), None, "only the key that failed");
        });
        // A key that works clears the message.
        set_key(Some("ctrl-alt-g"), cx);
        cx.update(|cx| assert_eq!(failure("ctrl-alt-f", cx), None));
        assert_eq!(*fake.live.borrow(), ["1g"]);
    }

    #[gpui::test]
    fn a_key_without_control_alt_or_win_is_refused(cx: &mut TestAppContext) {
        let (fake, _) = start(cx);
        set_key(Some("shift-f"), cx);
        assert!(fake.live.borrow().is_empty());
        cx.update(|cx| {
            assert_eq!(failure("shift-f", cx), Some(HotkeyError::Unsupported));
        });
    }
}
