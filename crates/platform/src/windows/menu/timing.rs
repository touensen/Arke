// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where the time of one extension's menu goes (#1925).
//!
//! The lower part of the right-click menu, the other programs' items, sometimes takes seconds
//! after Arke has sat idle. The whole Windows menu loads its extensions inside one call, so it can't
//! say which one was slow; an extension read on its own can: creating it, initializing it and its
//! `QueryContextMenu` are timed apart, and a slow one is named in the log with its COM class and
//! library, and whether the menu was the first after the host sat idle.

use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;

use crate::menu_handler::MenuHandler;

/// An extension that took this long in all is named in the log.
pub(super) const SLOW: Duration = Duration::from_millis(200);
/// One that took this long is a warning.
pub(super) const VERY_SLOW: Duration = Duration::from_secs(1);

/// What the host knows of the menu being opened: told by the host as each request comes in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenContext {
    /// How long the host was asked nothing before this menu, in ms.
    pub idle_ms: u64,
    /// This is the first menu after the host had been idle long enough to lower its priority.
    pub after_idle: bool,
    /// Its memory priority had been lowered.
    pub lowered: bool,
    /// Its working set had been handed back.
    pub trimmed: bool,
}

impl OpenContext {
    /// For the log.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "{} (host idle {} ms before, memory priority {}, working set {})",
            if self.after_idle {
                "first menu after idle"
            } else {
                "not the first after idle"
            },
            self.idle_ms,
            if self.lowered { "lowered" } else { "normal" },
            if self.trimmed { "trimmed" } else { "kept" },
        )
    }
}

static CONTEXT: Mutex<OpenContext> = Mutex::new(OpenContext {
    idle_ms: 0,
    after_idle: false,
    lowered: false,
    trimmed: false,
});

/// Tells the menu code what the host knows of the menu being opened.
pub fn set_open_context(context: OpenContext) {
    *CONTEXT.lock() = context;
}

/// What was last told with [`set_open_context`].
#[must_use]
pub fn open_context() -> OpenContext {
    *CONTEXT.lock()
}

/// How long each step of reading one extension's menu took.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Steps {
    /// `CoCreateInstance`: loading its library and making the object.
    pub create: Duration,
    /// `IShellExtInit::Initialize`.
    pub initialize: Duration,
    /// `QueryContextMenu`.
    pub query: Duration,
}

impl Steps {
    fn total(&self) -> Duration {
        self.create + self.initialize + self.query
    }
}

/// The library that holds `handler`'s COM class, as the registry names it.
fn library_of(handler: &MenuHandler) -> String {
    let at = format!(r"CLSID\{}\InprocServer32", handler.clsid);
    crate::windows::read_reg_string(HKEY_CLASSES_ROOT, &at, "")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "library unknown".to_owned())
}

/// `d` in whole ms.
fn ms(d: Duration) -> u128 {
    d.as_millis()
}

/// Logs how long `handler` took for `what` ("menu" or "drop menu"): a slow one at info, a very
/// slow one as a warning, the rest only for debugging. The log is the host's, which Arke writes to
/// its own.
pub(super) fn report(handler: &MenuHandler, what: &str, steps: &Steps) {
    let total = steps.total();
    if total < SLOW {
        log::debug!(
            "menu extension {} {}: {} ms for its {what}",
            handler.name,
            handler.clsid,
            ms(total)
        );
        return;
    }
    let line = format!(
        "menu extension {} {} ({}): {} ms for its {what}: create {} ms, initialize {} ms, \
         QueryContextMenu {} ms; {}",
        handler.name,
        handler.clsid,
        library_of(handler),
        ms(total),
        ms(steps.create),
        ms(steps.initialize),
        ms(steps.query),
        open_context().describe()
    );
    if total >= VERY_SLOW {
        log::warn!("{line}");
    } else {
        log::info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_context_says_what_the_host_was_doing() {
        let context = OpenContext {
            idle_ms: 45_000,
            after_idle: true,
            lowered: true,
            trimmed: true,
        };
        assert_eq!(
            context.describe(),
            "first menu after idle (host idle 45000 ms before, memory priority lowered, working \
             set trimmed)"
        );
        assert!(
            OpenContext::default()
                .describe()
                .starts_with("not the first after idle")
        );
    }

    #[test]
    fn steps_add_up() {
        let steps = Steps {
            create: Duration::from_millis(100),
            initialize: Duration::from_millis(20),
            query: Duration::from_millis(3),
        };
        assert_eq!(steps.total(), Duration::from_millis(123));
    }
}
