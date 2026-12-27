// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings > Keyboard shortcuts: every command with its keys. Click a key to record another in its
//! place, or "+" to record one more (#2399); Esc cancels, and Backspace is a key like any other
//! (#881 #891); the "×" of a key takes it away.
//! The commands are a list for a screen reader (#881): each row is an item named by the command and
//! its keys. The list is one Tab stop (the row the keyboard was last on): Up, Down, Home, End, Page
//! Up and Page Down move between the rows, Enter or Space on a row records its first key, Delete
//! takes all its keys away, and Tab goes on to the row's own buttons and then out of the list.
//! A key another command has is shown with a choice: swap the two, or move it here.
//! A command whose keys were changed has the "modified" bar and "↺" every changed setting has; when
//! another command was given one of its default keys since, "↺" asks the same way (#2415).
//!
//! Only changes are stored (`Settings::shortcuts`); `commands.rs` rebinds the keys when they
//! change, so a new shortcut works at once.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent, Keystroke, Role,
    SharedString, Subscription, Window, div, prelude::*,
};
use rust_i18n::t;

use super::SettingsPanel;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::commands::{self, Command, Overrides};
use crate::keynav::KeyStop as _;
use crate::platform::hotkey::HotkeyError;
use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// The page's own state: the search box and the key being recorded.
pub(super) struct Page {
    pub(super) search: Entity<TextInput>,
    _search: Subscription,
    recording: Option<Recording>,
    /// The keyboard's stop on each command's row, by command: the rows are a list the arrow keys
    /// move along (#881), so each keeps its focus from one frame to the next.
    rows: Rc<RefCell<HashMap<&'static str, FocusHandle>>>,
    /// The command whose row is the list's Tab stop now (see `section`).
    current: Cell<Option<&'static str>>,
}

/// Where the keyboard stands on a command's row, and the rows the arrow keys go to from it.
struct RowFocus {
    this: FocusHandle,
    /// Every row's stop, top to bottom, and this row's place among them.
    stops: Rc<[FocusHandle]>,
    row: usize,
    /// Whether this row is the list's one Tab stop (its buttons are, too).
    tab_stop: bool,
}

/// Which keys of a command are being given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// The key at this place (the first one, also when the command has none).
    Key(usize),
    /// One more key (#2399).
    New,
    /// Its default ones, some of which other commands have now (#2415): nothing is recorded, only
    /// the choice is waited for.
    Defaults,
}

/// A key being recorded, or default keys asked about.
struct Recording {
    /// The command getting the keys.
    id: &'static str,
    slot: Slot,
    /// The keys it would get that others have, each with the command that has it: the one just
    /// pressed, or the default ones. A choice is waited for once there are any.
    taken: Vec<(String, &'static str)>,
    /// Takes the key presses while recording (it is dropped when recording ends).
    _keys: Subscription,
}

impl Page {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsPanel>) -> Self {
        let search = cx.new(|cx| TextInput::new(t!("shortcuts.search").to_string(), cx).key_stop());
        let subscription = cx.subscribe_in(&search, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Changed) {
                cx.notify();
            }
        });
        Self {
            search,
            _search: subscription,
            recording: None,
            rows: Rc::default(),
            current: Cell::new(None),
        }
    }
}

/// The page: the search box with "Reset all", then a row per command.
pub(super) fn draw(p: &super::Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let parts = section(&p.s.shortcuts, &p.panel.shortcuts, p.window, cx);
    div()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .children(parts)
        .into_any_element()
}

impl SettingsPanel {
    /// Starts recording a key for `slot` of `id`, instead of any recording before.
    fn record_shortcut(&mut self, id: &'static str, slot: Slot, cx: &mut Context<Self>) {
        self.choose_shortcut(id, slot, Vec::new(), cx);
    }

    /// Waits for a key for `slot` of `id`, or for the choice about the keys `taken`.
    fn choose_shortcut(
        &mut self,
        id: &'static str,
        slot: Slot,
        taken: Vec<(String, &'static str)>,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let keys = cx.intercept_keystrokes(move |event, _, cx| {
            let key = event.keystroke.clone();
            // The page may be closed by now; the key then goes nowhere.
            let used = this.update(cx, |this, cx| this.shortcut_pressed(&key, cx));
            if used.unwrap_or(true) {
                cx.stop_propagation();
            }
        });
        self.shortcuts.recording = Some(Recording {
            id,
            slot,
            taken,
            _keys: keys,
        });
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.shortcuts.recording = None;
        cx.notify();
    }

    /// A key pressed while recording: Esc gives up, a key that cannot be a shortcut is ignored,
    /// one that is free is taken, one that another command has waits for a choice. Backspace is a
    /// key like the others (#881 #891); the "×" of a key takes it away.
    ///
    /// Returns whether the key was for this: while a choice is waited for, Tab and a key that
    /// cannot be a shortcut go on, so that Tab and Enter reach the choice.
    fn shortcut_pressed(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(recording) = self.shortcuts.recording.as_mut() else {
            return false;
        };
        if key.key == "escape" && !key.modifiers.modified() {
            self.stop_recording(cx);
            return true;
        }
        let at = match recording.slot {
            Slot::Key(at) => Some(at),
            Slot::New => None,
            Slot::Defaults => return false,
        };
        let id = recording.id;
        let m = key.modifiers;
        let moves = key.key == "tab" && !(m.control || m.alt || m.platform);
        if moves && !recording.taken.is_empty() {
            return false;
        }
        if !commands::find(id).is_some_and(|c| commands::assignable_to(c, key)) {
            return recording.taken.is_empty();
        }
        let Some(chord) = commands::chord_of(key) else {
            return true;
        };
        let overrides = &SettingsStore::global(cx).read(cx).settings.shortcuts;
        if let Some(other) = commands::holder(&chord, id, overrides) {
            recording.taken = vec![(chord, other.id)];
            cx.notify();
            return true;
        }
        self.stop_recording(cx);
        change_keys(cx, |keys| commands::assign(keys, id, at, &chord, false));
        true
    }

    /// Gives `id` its default keys back, or asks first when others have some of them.
    fn reset_shortcut(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let taken: Vec<(String, &'static str)> = {
            let overrides = &SettingsStore::global(cx).read(cx).settings.shortcuts;
            commands::taken_defaults(id, overrides)
                .into_iter()
                .map(|(key, other)| (key, other.id))
                .collect()
        };
        if taken.is_empty() {
            self.stop_recording(cx);
            change_keys(cx, |keys| commands::reset(keys, id));
        } else {
            self.choose_shortcut(id, Slot::Defaults, taken, cx);
        }
    }

    /// The choice is made: the keys go to the command they were pressed (or are the default) for.
    fn take_shortcut(&mut self, cx: &mut Context<Self>) {
        let Some(Recording {
            id, slot, taken, ..
        }) = self.shortcuts.recording.take()
        else {
            return;
        };
        cx.notify();
        let at = match slot {
            Slot::Defaults => {
                change_keys(cx, |keys| commands::reset(keys, id));
                return;
            }
            Slot::Key(at) => Some(at),
            Slot::New => None,
        };
        for (chord, _) in taken {
            change_keys(cx, |keys| commands::assign(keys, id, at, &chord, true));
        }
    }
}

/// Changes the shortcuts in the settings.
fn change_keys(cx: &mut App, change: impl FnOnce(&mut Overrides)) {
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|s| change(&mut s.shortcuts), cx);
    });
}

fn button(
    id: impl Into<gpui::ElementId>,
    selector: String,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    crate::components::Button::new(id, label.clone())
        .into_div()
        .debug_selector(move || selector)
        .a11y_button(label)
        .key_stop()
        .on_click(on_click)
}

/// The focus handles of the rows `shown`, and the command whose row is the list's Tab stop: one
/// for the whole list, which moves with the keyboard (#881), as every list of rows in Settings is
/// ([`crate::keynav::list_stop`]).
fn row_stops(
    page: &Page,
    shown: &[(usize, &'static Command)],
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> (Option<&'static str>, Rc<[FocusHandle]>) {
    let ids: Vec<&'static str> = shown.iter().map(|(_, command)| command.id).collect();
    let mut handles: Vec<FocusHandle> = {
        let mut known = page.rows.borrow_mut();
        ids.iter()
            .map(|id| {
                known
                    .entry(*id)
                    .or_insert_with(|| cx.focus_handle().tab_index(0))
                    .clone()
            })
            .collect()
    };
    let mut last = page.current.get();
    let at = crate::keynav::list_stop(&ids, &mut handles, &mut last, window, cx);
    page.current.set(last);
    (at.map(|at| ids[at]), handles.into())
}

/// The category: search box with "Reset all", then one row per command.
pub(super) fn section(
    overrides: &Overrides,
    page: &Page,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> Vec<AnyElement> {
    let query = page.search.read(cx).query_text();
    let shown: Vec<(usize, &'static Command)> = {
        let all: Vec<(usize, &'static Command)> = commands::all().into_iter().enumerate().collect();
        let texts: Vec<String> = all
            .iter()
            .map(|(_, c)| {
                // Every key the row shows, so a command is found by its second key too.
                let keys: Vec<String> = commands::keys_of(c, overrides)
                    .iter()
                    .map(|k| commands::display(k, cx))
                    .collect();
                format!("{} {}", c.label(cx), keys.join(" "))
            })
            .collect();
        arke_core::filter::rank_paths(&texts, &query)
            .into_iter()
            .map(|m| all[m.index])
            .collect()
    };

    let field = crate::components::field(&page.search, window, cx)
        .debug_selector(|| "shortcuts-search".to_owned())
        .flex_1()
        .min_w_0();
    let reset_all = (!overrides.is_empty()).then(|| {
        let selector = "shortcuts-reset-all".to_owned();
        button(
            "shortcuts-reset-all",
            selector,
            t!("shortcuts.reset_all"),
            |_, _, cx| change_keys(cx, Overrides::clear),
        )
    });
    let bar = div()
        .flex()
        .items_center()
        .gap(theme::s_12())
        .child(field)
        .children(reset_all)
        .into_any_element();

    let recording = page.recording.as_ref();
    let (current, stops) = row_stops(page, &shown, window, cx);
    let rows: Vec<AnyElement> = shown
        .iter()
        .enumerate()
        .map(|(row, (ix, command))| {
            let focus = RowFocus {
                this: stops[row].clone(),
                stops: Rc::clone(&stops),
                row,
                tab_stop: Some(command.id) == current,
            };
            command_row(row, *ix, command, (overrides, recording), focus, cx)
        })
        .collect();
    let list = div()
        .id("shortcuts-list")
        .a11y(Role::List, t!("settings.shortcuts").into_owned())
        .flex()
        .flex_col()
        .rounded(theme::r_8())
        .bg(theme::card())
        .border_1()
        .border_color(theme::line())
        .overflow_hidden()
        .when(rows.is_empty(), |d| {
            d.child(
                div()
                    .h(theme::s_32() + theme::s_12())
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .text_color(theme::text_subtle())
                    .child(t!("shortcuts.no_match").to_string()),
            )
        })
        .children(rows)
        .into_any_element();
    vec![bar, list]
}

/// A command's row, for the parts of it that are drawn on their own.
struct Row<'a> {
    ix: usize,
    command: &'static Command,
    /// Its keys, as shown.
    keys: &'a [String],
    /// What is waited for in this row.
    mine: Option<&'a Recording>,
    /// Whether its buttons are in the Tab order: the list is one Tab stop, so only those of the
    /// row the keyboard last stood on are (#881).
    in_tab_order: bool,
    /// The row's own stop, where the keyboard goes back to when a button goes away.
    stop: &'a FocusHandle,
    group: SharedString,
}

impl Row<'_> {
    /// A button of the row seen only while the pointer or the keyboard is on the row.
    fn quiet_button(
        &self,
        (part, icon): (&str, Icon),
        size: crate::components::IconButtonSize,
        label: String,
        cx: &Context<SettingsPanel>,
        run: impl Fn(&mut SettingsPanel, &mut Context<SettingsPanel>) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let selector = format!("shortcut-{part}");
        let id = SharedString::from(selector.clone());
        let button = crate::components::IconButton::new(id, icon, label.clone())
            .size(size)
            .quiet();
        let button = if self.in_tab_order {
            button.key_stop()
        } else {
            button
        };
        let stop = self.stop.clone();
        button
            .selector(selector)
            .tooltip(crate::workspace::tooltip(label))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                run(this, cx);
                // The button goes with the change: the keyboard stays on the row, whether it was
                // pressed with the pointer or the keys.
                window.focus(&stop, cx);
            }))
            .into_div()
            .opacity(0.)
            .group_hover(self.group.clone(), |s| s.opacity(1.))
            .focus(|s| s.opacity(1.))
    }

    /// What a click records a key for: a key, "Not set", or the place of the one waited for.
    /// A ghost around the key's label: no outline at rest, only while waiting. `name` is the one
    /// of a stop of its own.
    fn key_button(
        &self,
        part: &str,
        slot: Slot,
        name: Option<String>,
        cx: &Context<SettingsPanel>,
    ) -> gpui::Stateful<gpui::Div> {
        let selector = format!("shortcut-{part}");
        let id = self.command.id;
        let stop = self.stop.clone();
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .min_h(theme::h_ctl_sm())
            .px(theme::s_8())
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_8())
            .border_1()
            .border_color(theme::clear())
            .cursor_pointer()
            .text_size(theme::fs_12())
            .hover(|s| s.bg(theme::wash()))
            .when_some(name, |d, name| {
                let d = d.a11y_button(name);
                if self.in_tab_order { d.key_stop() } else { d }
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&stop, cx);
                this.record_shortcut(id, slot, cx);
            }))
    }

    /// The place a key is waited for in.
    fn waiting(&self, part: &str, slot: Slot, cx: &Context<SettingsPanel>) -> AnyElement {
        self.key_button(part, slot, None, cx)
            .border_color(theme::signal_line())
            .bg(theme::signal_wash())
            .child(t!("shortcuts.press").to_string())
            .into_any_element()
    }

    /// The command's keys, each to change with a click and with its "×", and the "+" for one more.
    /// Enter on the row records its first key; with several, each is a stop of its own as well.
    fn keys(&self, cx: &Context<SettingsPanel>) -> AnyElement {
        let id = self.command.id;
        let slot = self.mine.map(|r| r.slot);
        // "go_up" for the first key, "go_up-2" for the second.
        let part = |of: &str, at: usize| match at {
            0 => format!("{of}-{id}"),
            _ => format!("{of}-{id}-{}", at + 1),
        };
        let mut cells: Vec<AnyElement> = Vec::new();
        for (at, key) in self.keys.iter().enumerate() {
            let here = Slot::Key(at);
            if slot == Some(here) {
                cells.push(self.waiting(&part("key", at), here, cx));
                continue;
            }
            let name = (self.keys.len() > 1).then(|| t!("shortcuts.change", key = key).into());
            let cap = self
                .key_button(&part("key", at), here, name, cx)
                .child(crate::components::Keycap::new(key.clone()));
            // It takes the key away, now that Backspace is a key to record (#881 #891).
            let remove = self.mine.is_none().then(|| {
                self.quiet_button(
                    (&part("clear", at), Icon::Close),
                    crate::components::IconButtonSize::Small,
                    t!("shortcuts.remove", key = key, name = self.command.label(cx)).into_owned(),
                    cx,
                    move |_, cx| change_keys(cx, |keys| commands::remove_key(keys, id, at)),
                )
            });
            cells.push(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(cap)
                    // In the key's own padding: the keys stand closer together.
                    .child(div().ml(-theme::s_8()).size(theme::s_20()).children(remove))
                    .into_any_element(),
            );
        }
        if self.keys.is_empty() {
            let first = Slot::Key(0);
            cells.push(if slot == Some(first) {
                self.waiting(&part("key", 0), first, cx)
            } else {
                self.key_button(&part("key", 0), first, None, cx)
                    // Under the keys of the other rows, which have an "×" after them.
                    .mr(theme::s_20() - theme::s_8())
                    .text_color(theme::text_muted())
                    .child(t!("shortcuts.none").to_string())
                    .into_any_element()
            });
        } else if slot == Some(Slot::New) {
            cells.push(self.waiting(&format!("key-{id}-new"), Slot::New, cx));
        } else if slot.is_none() && !self.command.global {
            // The system takes one key for a command that works in every program. Before the keys,
            // so that they end at the same place in every row.
            cells.insert(
                0,
                self.quiet_button(
                    (&format!("add-{id}"), Icon::Plus),
                    crate::components::IconButtonSize::Small,
                    t!("shortcuts.add", name = self.command.label(cx)).into_owned(),
                    cx,
                    move |this, cx| this.record_shortcut(id, Slot::New, cx),
                )
                .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .max_w(gpui::relative(0.6))
            .children(cells)
            .into_any_element()
    }

    /// The choice about keys other commands have: take them, or leave everything as it is. Both
    /// buttons go away with it, and the keyboard goes back to the row.
    fn choice(&self, cx: &Context<SettingsPanel>) -> Option<AnyElement> {
        let recording = self.mine.filter(|r| !r.taken.is_empty())?;
        let id = self.command.id;
        // The other command gets the key this one takes the place of, if there is one.
        let swaps = matches!(recording.slot, Slot::Key(at) if at < self.keys.len());
        let take = if swaps {
            t!("shortcuts.swap")
        } else {
            t!("shortcuts.take")
        };
        let (to_row, to_row_too) = (self.stop.clone(), self.stop.clone());
        Some(
            div()
                .flex()
                .flex_none()
                .gap(theme::s_8())
                .child(button(
                    ("shortcut-swap", self.ix),
                    format!("shortcut-swap-{id}"),
                    take,
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        window.focus(&to_row, cx);
                        this.take_shortcut(cx);
                    }),
                ))
                .child(button(
                    ("shortcut-cancel", self.ix),
                    format!("shortcut-cancel-{id}"),
                    t!("shortcuts.cancel"),
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        window.focus(&to_row_too, cx);
                        this.stop_recording(cx);
                    }),
                ))
                .into_any_element(),
        )
    }
}

/// What a command's row says under its name: the keys others have while a choice is waited for,
/// or, for a command that works in every program, that it does or why its key didn't register.
fn notes(
    command: &Command,
    keys: &[String],
    mine: Option<&Recording>,
    cx: &Context<SettingsPanel>,
) -> Vec<String> {
    let taken: Vec<String> = mine
        .into_iter()
        .flat_map(|r| &r.taken)
        .map(|(chord, other)| {
            let other = commands::find(other).map_or_default(|c| c.label(cx));
            t!(
                "shortcuts.taken",
                key = commands::display(chord, cx),
                command = other
            )
            .into_owned()
        })
        .collect();
    if !taken.is_empty() || !command.global {
        return taken;
    }
    let failed = keys
        .first()
        .and_then(|k| crate::global_hotkey::failure(k, cx));
    vec![match (failed, keys.first()) {
        (Some(HotkeyError::Taken), Some(key)) => {
            t!("shortcuts.global_taken", key = commands::display(key, cx)).into_owned()
        }
        (Some(_), Some(key)) => {
            t!("shortcuts.global_failed", key = commands::display(key, cx)).into_owned()
        }
        _ => t!("shortcuts.global").into_owned(),
    }]
}

/// The row's name for a screen reader: the command and its keys, or that new keys are being waited
/// for (#322, #881), after what there is to choose about.
fn spoken(
    command: &Command,
    keys: &[String],
    mine: Option<&Recording>,
    notes: &[String],
    cx: &App,
) -> String {
    let mut said = vec![command.label(cx)];
    if let Some(waited) = mine {
        if !waited.taken.is_empty() {
            said.extend_from_slice(notes);
        }
        if waited.slot != Slot::Defaults {
            said.push(t!("shortcuts.press").into_owned());
        }
    } else if keys.is_empty() {
        said.push(t!("shortcuts.none").into_owned());
    } else {
        said.extend_from_slice(keys);
    }
    said.join(", ")
}

fn command_row(
    row: usize,
    ix: usize,
    command: &'static Command,
    (overrides, recording): (&Overrides, Option<&Recording>),
    focus: RowFocus,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let id = command.id;
    let mine = recording.filter(|r| r.id == id);
    let changed = overrides.contains_key(id);
    let keys = commands::keys_of(command, overrides);
    // What is shown and what a screen reader says are the same text (#883).
    let shown: Vec<String> = keys.iter().map(|k| commands::display(k, cx)).collect();

    let notes = notes(command, &keys, mine, cx);

    let group = SharedString::from(format!("shortcut-row-{id}"));
    let parts = Row {
        ix,
        command,
        keys: &shown,
        mine,
        in_tab_order: focus.tab_stop,
        stop: &focus.this,
        group: group.clone(),
    };
    let key_buttons = parts.keys(cx);
    let choice = parts.choice(cx);
    let asks = choice.is_some();
    // The same "↺" as the other settings' rows; the row's bar says its keys were changed.
    let reset = (changed && mine.is_none()).then(|| {
        parts.quiet_button(
            (&format!("reset-{id}"), Icon::Restore),
            crate::components::IconButtonSize::Medium,
            t!("settings.reset_row", name = command.label(cx)).into_owned(),
            cx,
            move |this, cx| this.reset_shortcut(id, cx),
        )
    });

    let RowFocus {
        this: row_focus,
        stops,
        row: here,
        ..
    } = focus;
    let has_keys = !keys.is_empty();
    let choosing = mine.is_some();
    let on_keys = {
        cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            // Only the row's own keys: a button in it has its own Enter and Space.
            if !row_focus.is_focused(window) || key.modifiers.modified() {
                return;
            }
            // The arrows go along the list (`keynav::list_row`).
            match key.key.as_str() {
                // Not while a choice is waited for: its buttons are the next stops.
                "enter" | "space" if !choosing => this.record_shortcut(id, Slot::Key(0), cx),
                // The row's keys go; the keyboard stays on it.
                "delete" if has_keys && !choosing => {
                    change_keys(cx, |keys| commands::clear(keys, id));
                }
                _ => return,
            }
            cx.stop_propagation();
        })
    };

    let el = div()
        .id(("shortcut-row", ix))
        // One item of the list, named by the command and its keys.
        .a11y_lazy(Role::ListItem, || spoken(command, &shown, mine, &notes, cx));
    crate::keynav::list_row(el, stops, here, crate::keynav::RowFocus::Ring)
        .on_key_down(on_keys)
        .relative()
        .group(group)
        .min_h(theme::s_32() + theme::s_16())
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_12())
        .when(asks, |d| d.flex_wrap().justify_end())
        .when(row > 0, |d| d.border_t_1().border_color(theme::line()))
        .when(changed, |d| {
            d.child(
                div()
                    .debug_selector(move || format!("modified shortcut {id}"))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(theme::scaled_px(3.))
                    .bg(theme::signal()),
            )
        })
        .child(
            div()
                // What there is to choose about has the row's width: the buttons and all the keys
                // go under it.
                .map(|d| if asks { d.w_full() } else { d.flex_1() })
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(div().child(command.label(cx)))
                .children(notes.iter().map(|note| {
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(note.clone())
                })),
        )
        .children(choice)
        .children(reset)
        .child(key_buttons)
        .into_any_element()
}
