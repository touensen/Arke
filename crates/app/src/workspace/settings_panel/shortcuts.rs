//! Settings > Keyboard shortcuts: every command with its keys. Click a key to record a new one,
//! Esc cancels, and Backspace is a key like any other (#881 #891); a row's "×" takes its keys away.
//! The commands are a list for a screen reader (#881): each row is an item named by the command and
//! its keys. The list is one Tab stop (the row the keyboard was last on): Up, Down, Home, End, Page
//! Up and Page Down move between the rows, Enter or Space on a row starts recording, Delete takes
//! its keys away, and Tab goes on to the row's own buttons and then out of the list.
//! A key another command has is shown with a choice to swap the two.
//! A command whose keys were changed has the "modified" bar and "↺" every changed setting has.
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
use crate::commands::{self, COMMANDS, Command, Overrides};
use crate::keynav::KeyStop as _;
use crate::platform::hotkey::HotkeyError;
use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// The page's own state: the search box and the key being recorded.
pub(super) struct Page {
    search: Entity<TextInput>,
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

/// How many rows Page Up and Page Down move.
const PAGE_ROWS: usize = 8;

struct Recording {
    /// The command getting a new key.
    id: &'static str,
    /// The key pressed, and the command that has it.
    conflict: Option<(String, &'static str)>,
    /// Takes every key press while recording (it is dropped when recording ends).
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
    /// Starts recording a new key for `id`, instead of any recording before.
    fn record_shortcut(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let keys = cx.intercept_keystrokes(move |event, _, cx| {
            cx.stop_propagation();
            let key = event.keystroke.clone();
            // The page may be closed by now; the key then goes nowhere.
            let _ = this.update(cx, |this, cx| this.shortcut_pressed(&key, cx));
        });
        self.shortcuts.recording = Some(Recording {
            id,
            conflict: None,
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
    /// key like the others (#881 #891); the "×" on a row takes its keys away.
    fn shortcut_pressed(&mut self, key: &Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.recording.as_mut() else {
            return;
        };
        if key.key == "escape" && !key.modifiers.modified() {
            self.stop_recording(cx);
            return;
        }
        if !commands::find(recording.id).is_some_and(|c| commands::assignable_to(c, key)) {
            return;
        }
        let Some(chord) = commands::chord_of(key) else {
            return;
        };
        let id = recording.id;
        let overrides = SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts
            .clone();
        if let Some(other) = commands::holder(&chord, id, &overrides) {
            recording.conflict = Some((chord, other.id));
            cx.notify();
            return;
        }
        self.stop_recording(cx);
        Self::assign_shortcut(id, chord, false, cx);
    }

    /// Takes every key of `id` away.
    fn clear_shortcut(id: &'static str, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| commands::clear(&mut s.shortcuts, id), cx);
        });
    }

    fn assign_shortcut(id: &'static str, chord: String, swap: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| commands::assign(&mut s.shortcuts, id, &chord, swap), cx);
        });
    }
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
/// for the whole list, which moves with the keyboard (#881). It is the row that has the focus (or
/// a button of its own that has it), else the one it was last on, else the first.
fn row_stops(
    page: &Page,
    shown: &[(usize, &'static Command)],
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> (Option<&'static str>, Rc<[FocusHandle]>) {
    let handles: Vec<FocusHandle> = {
        let mut known = page.rows.borrow_mut();
        shown
            .iter()
            .map(|(_, command)| {
                known
                    .entry(command.id)
                    .or_insert_with(|| cx.focus_handle().tab_index(0))
                    .clone()
            })
            .collect()
    };
    let current = shown
        .iter()
        .zip(&handles)
        .find(|(_, handle)| handle.contains_focused(window, cx))
        .map(|((_, command), _)| command.id)
        .or_else(|| {
            page.current
                .get()
                .filter(|id| shown.iter().any(|(_, command)| command.id == *id))
        })
        .or_else(|| shown.first().map(|(_, command)| command.id));
    page.current.set(current);
    let stops = shown
        .iter()
        .zip(handles)
        .map(|((_, command), handle)| handle.tab_stop(Some(command.id) == current))
        .collect();
    (current, stops)
}

/// The category: search box with "Reset all", then one row per command.
pub(super) fn section(
    overrides: &Overrides,
    page: &Page,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> Vec<AnyElement> {
    let query = page.search.read(cx).committed_text();
    let shown: Vec<(usize, &'static Command)> = {
        let all: Vec<(usize, &'static Command)> = COMMANDS.iter().enumerate().collect();
        let texts: Vec<String> = all
            .iter()
            .map(|(_, c)| {
                // Every key the row shows, so a command is found by its second key too.
                let keys: Vec<String> = commands::keys_of(c, overrides)
                    .iter()
                    .map(|k| commands::display(k, cx))
                    .collect();
                format!("{} {}", c.label(), keys.join(" "))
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
            |_, _, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| s.shortcuts.clear(), cx);
                });
            },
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

#[expect(
    clippy::too_many_lines,
    reason = "one settings row: name, note, key, and the buttons that go with it"
)]
fn command_row(
    row: usize,
    ix: usize,
    command: &'static Command,
    (overrides, recording): (&Overrides, Option<&Recording>),
    focus: RowFocus,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let id = command.id;
    // The list is one Tab stop: only the row the keyboard last stood on and its buttons are in
    // the Tab order (#881).
    let in_tab_order = focus.tab_stop;
    let mine = recording.filter(|r| r.id == id);
    let changed = overrides.contains_key(id);
    let keys = commands::keys_of(command, overrides);
    // What is shown and what a screen reader says are the same text (#883).
    let shown: Vec<String> = keys.iter().map(|k| commands::display(k, cx)).collect();

    let note = mine
        .and_then(|r| r.conflict.as_ref())
        .map(|(chord, other)| {
            let other = commands::find(other).map_or_default(Command::label);
            t!(
                "shortcuts.taken",
                key = commands::display(chord, cx),
                command = other
            )
            .into_owned()
        });

    // A command that works in every program says so, and why its key didn't register.
    let note = note.or_else(|| {
        command.global.then(|| {
            let failed = keys
                .first()
                .and_then(|k| crate::global_hotkey::failure(k, cx));
            match (failed, keys.first()) {
                (Some(HotkeyError::Taken), Some(key)) => {
                    t!("shortcuts.global_taken", key = commands::display(key, cx)).into_owned()
                }
                (Some(_), Some(key)) => {
                    t!("shortcuts.global_failed", key = commands::display(key, cx)).into_owned()
                }
                _ => t!("shortcuts.global").into_owned(),
            }
        })
    });

    // The row's name for a screen reader: the command and its keys, or that new keys are being
    // waited for (#322, #881).
    let name = || {
        let keys = if mine.is_some() {
            t!("shortcuts.press").into_owned()
        } else if keys.is_empty() {
            t!("shortcuts.none").into_owned()
        } else {
            shown.join(", ")
        };
        format!("{}, {keys}", command.label())
    };

    // Keys as filled labels, the button around them a ghost: no outlines at rest, only while
    // waiting for new keys. The row is what the keyboard and a screen reader meet (Enter on it
    // records), so this is for the pointer.
    let key_button = div()
        .id(("shortcut-key", ix))
        .debug_selector(move || format!("shortcut-key-{id}"))
        .min_h(theme::h_ctl_sm())
        .px(theme::s_8())
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_6())
        .rounded(theme::r_8())
        .border_1()
        .cursor_pointer()
        .text_size(theme::fs_12())
        .when(mine.is_some(), |d| {
            d.border_color(theme::signal_line())
                .bg(theme::signal_wash())
        })
        .when(mine.is_none(), |d| {
            d.border_color(theme::clear())
                .hover(|s| s.bg(theme::wash()))
        })
        .when(mine.is_some(), |d| {
            d.child(t!("shortcuts.press").to_string())
        })
        .when(mine.is_none(), |d| {
            if keys.is_empty() {
                d.text_color(theme::text_muted())
                    .child(t!("shortcuts.none").to_string())
            } else {
                d.children(
                    shown
                        .iter()
                        .map(|k| crate::components::Keycap::new(k.clone())),
                )
            }
        })
        .on_click({
            // The keys cap isn't a stop of its own: a click on it puts the keyboard on its row.
            let row_focus = focus.this.clone();
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&row_focus, cx);
                this.record_shortcut(id, cx);
            })
        });

    let conflict = mine.and_then(|r| r.conflict.clone());
    // Swap and Cancel go away with the choice: the keyboard goes back to the row.
    let choices = conflict.map(|(chord, _)| {
        let (to_row, to_row_too) = (focus.this.clone(), focus.this.clone());
        div()
            .flex()
            .flex_none()
            .gap(theme::s_8())
            .child(button(
                ("shortcut-swap", ix),
                format!("shortcut-swap-{id}"),
                t!("shortcuts.swap"),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    window.focus(&to_row, cx);
                    this.stop_recording(cx);
                    SettingsPanel::assign_shortcut(id, chord.clone(), true, cx);
                }),
            ))
            .child(button(
                ("shortcut-cancel", ix),
                format!("shortcut-cancel-{id}"),
                t!("shortcuts.cancel"),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    window.focus(&to_row_too, cx);
                    this.stop_recording(cx);
                }),
            ))
    });
    // The same "↺" as the other settings' rows: seen while the pointer or the keyboard is on the
    // row, and the row's bar says its keys were changed.
    let group = SharedString::from(format!("shortcut-row-{id}"));
    let reset = (changed && mine.is_none()).then(|| {
        let row_focus = focus.this.clone();
        let label = t!("settings.reset_row", name = command.label()).into_owned();
        let button = crate::components::IconButton::new(
            ("shortcut-reset", ix),
            Icon::Restore,
            label.clone(),
        )
        .size(crate::components::IconButtonSize::Medium)
        .quiet();
        let button = if in_tab_order {
            button.key_stop()
        } else {
            button
        };
        button
            .selector(format!("shortcut-reset-{id}"))
            .tooltip(crate::workspace::tooltip(label))
            .on_click(move |_: &ClickEvent, window, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(
                        |s| {
                            s.shortcuts.remove(id);
                        },
                        cx,
                    );
                });
                // The "↺" goes with the change: the keyboard stays on the row, whether it was
                // pressed with the pointer or the keys.
                window.focus(&row_focus, cx);
            })
            .into_div()
            .opacity(0.)
            .group_hover(group.clone(), |s| s.opacity(1.))
            .focus(|s| s.opacity(1.))
    });

    // The "×" takes the keys away, now that Backspace is a key to record (#881 #891): shown the
    // same way, with the pointer or the keyboard on the row.
    let clear = (!keys.is_empty() && mine.is_none()).then(|| {
        let row_focus = focus.this.clone();
        let label = t!("shortcuts.clear", name = command.label()).into_owned();
        let button =
            crate::components::IconButton::new(("shortcut-clear", ix), Icon::Close, label.clone())
                .size(crate::components::IconButtonSize::Small)
                .quiet();
        let button = if in_tab_order {
            button.key_stop()
        } else {
            button
        };
        button
            .selector(format!("shortcut-clear-{id}"))
            .tooltip(crate::workspace::tooltip(label))
            .on_click(move |_: &ClickEvent, window, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| commands::clear(&mut s.shortcuts, id), cx);
                });
                // The "×" goes with the keys: the keyboard stays on the row.
                window.focus(&row_focus, cx);
            })
            .into_div()
            .opacity(0.)
            .group_hover(group.clone(), |s| s.opacity(1.))
            .focus(|s| s.opacity(1.))
    });

    let RowFocus {
        this: row_focus,
        stops,
        row: here,
        ..
    } = focus;
    let has_keys = !keys.is_empty();
    let on_keys = {
        let row_focus = row_focus.clone();
        cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            // Only the row's own keys: a button in it has its own Enter and Space.
            if !row_focus.is_focused(window) || key.modifiers.modified() {
                return;
            }
            let last = stops.len().saturating_sub(1);
            let to = match key.key.as_str() {
                "enter" | "space" => {
                    this.record_shortcut(id, cx);
                    None
                }
                // The row's keys go; the keyboard stays on it.
                "delete" => {
                    if has_keys {
                        SettingsPanel::clear_shortcut(id, cx);
                    }
                    None
                }
                "down" => Some((here + 1).min(last)),
                "up" => Some(here.saturating_sub(1)),
                "pagedown" => Some((here + PAGE_ROWS).min(last)),
                "pageup" => Some(here.saturating_sub(PAGE_ROWS)),
                "home" => Some(0),
                "end" => Some(last),
                _ => return,
            };
            if let Some(to) = to.and_then(|to| stops.get(to)) {
                crate::keynav::focus(to, window, cx);
            }
            cx.stop_propagation();
        })
    };

    div()
        .id(("shortcut-row", ix))
        // One item of the list, named by the command and its keys.
        .a11y_lazy(Role::ListItem, name)
        .track_focus(&row_focus)
        .key_stop_plain()
        .focus_visible(|s| s.bg(theme::wash()))
        .on_key_down(on_keys)
        .relative()
        .group(group)
        .min_h(theme::s_32() + theme::s_16())
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_12())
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
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(div().child(command.label()))
                .children(note.map(|note| {
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(note)
                })),
        )
        .children(choices)
        .children(reset)
        .children(clear)
        .child(key_button)
        .into_any_element()
}
