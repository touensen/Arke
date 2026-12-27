// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings back to their defaults: a row whose setting differs from its default has a thin
//! accent bar at its left edge; on hover or with the keyboard on it a "↺" before its control puts
//! it back, and its menu (right-click, Shift+F10) says what the default is. "Reset this page"
//! beside the page's title and "Reset all" in General › Settings data ask first, then offer
//! "Undo". "Reset all" only resets settings: the user's own lists stay, and so does what changes
//! Windows itself (`registry.rs`).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, KeyBinding, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Window, actions, canvas, div, prelude::*, svg,
};
use rust_i18n::t;

use super::registry::{self, PAGES, PageId, Row};
use super::rows::{self, card, set};
use super::{Page, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{
    Button, ButtonVariant, Dialog, DialogButtons, DialogWidth, IconButton, IconButtonSize,
};
use crate::motion::Leaving;
use crate::settings::{Settings, SettingsStore};
use crate::theme;

actions!(workspace, [CancelReset]);

/// The confirmation's key context: Esc cancels it.
const CONTEXT: &str = "SettingsResetDialog";

/// The id of a row's menu while it is open (a dropdown of its own, `rows::Dropdown`).
pub(super) const ROW_MENU: &str = "settings-row-menu";

/// Names shown in "Reset this page"'s confirmation; the rest are counted.
const NAMES_SHOWN: usize = 5;

pub(super) fn bind_keys(cx: &mut App) {
    // Tab staying in the dialog is the dialog's own (`components::dialog`).
    cx.bind_keys([KeyBinding::new("escape", CancelReset, Some(CONTEXT))]);
}

thread_local! {
    /// The row being drawn, for its row function to put its "↺" in (`rows.rs`). Set and taken
    /// within one draw.
    static MARK: RefCell<Option<Mark>> = const { RefCell::new(None) };
}

/// A row holding a setting, as it is drawn.
#[derive(Clone)]
pub(super) struct Mark {
    row: &'static Row,
    modified: bool,
    /// The "↺"'s focus, while the row is modified.
    focus: Option<FocusHandle>,
}

impl Mark {
    pub(super) fn new(
        row: &'static Row,
        modified: bool,
        panel: &SettingsPanel,
        cx: &mut App,
    ) -> Self {
        let focus = modified.then(|| panel.reset_handle(row.key, cx));
        Self {
            row,
            modified,
            focus,
        }
    }
}

/// The row drawn next is `mark`'s.
pub(super) fn begin(mark: Option<Mark>) {
    MARK.set(mark);
}

/// The row is drawn.
pub(super) fn end() {
    MARK.set(None);
}

/// The "↺" of the row being drawn, once, while its setting differs from the default. `back`:
/// after a reset the keyboard goes to the control before it (an expanding card's header) rather
/// than the one after it.
pub(super) fn take_reset(back: bool) -> Option<AnyElement> {
    let mark = MARK.with_borrow_mut(Option::take)?;
    let focus = mark.focus?;
    Some(reset_button(mark.row, focus, back))
}

/// The hover group of a row: its "↺" shows while the pointer is on the row.
fn group_name(key: &'static str) -> SharedString {
    SharedString::from(format!("settings-row-{key}"))
}

/// The "↺" before a modified row's control: there all the time for the keyboard and screen
/// readers, seen while the pointer is on the row or the keyboard on it.
fn reset_button(row: &'static Row, focus: FocusHandle, back: bool) -> AnyElement {
    let key = row.key;
    let label = t!("settings.reset_row", name = t!(row.title)).into_owned();
    let held = focus.clone();
    IconButton::new(
        SharedString::from(format!("settings-reset-{key}")),
        Icon::Restore,
        label.clone(),
    )
    .size(IconButtonSize::Medium)
    .quiet()
    .key_stop()
    .selector(format!("reset {key}"))
    .tooltip(crate::workspace::tooltip(label))
    .on_click(move |_: &ClickEvent, window, cx| {
        // Not the click of an expanding card's header around it too.
        cx.stop_propagation();
        let keys = held.is_focused(window);
        reset_row(row, cx);
        // The "↺" goes with the change: the keyboard stays on the row, on its control.
        if keys {
            if back {
                crate::keynav::prev(window, cx);
            } else {
                crate::keynav::next(window, cx);
            }
        }
    })
    .into_div()
    .track_focus(&focus)
    .opacity(0.)
    .group_hover(group_name(key), |s| s.opacity(1.))
    .focus(|s| s.opacity(1.))
    .into_any_element()
}

/// Puts `row`'s setting back to its default.
fn reset_row(row: &'static Row, cx: &mut App) {
    let Some(value) = row.value() else {
        return;
    };
    registry::with_defaults(|defaults| set(cx, |s| (value.copy)(s, defaults)));
}

/// Whether `key` opens a context menu: Shift+F10 or the menu key.
fn menu_key(key: &gpui::Keystroke) -> bool {
    let m = key.modifiers;
    (key.key == "f10" && m.shift && !m.control && !m.alt && !m.platform)
        || (key.key == "menu" && !m.modified())
}

/// A drawn row holding a setting: while it differs from the default, the accent bar at its left
/// edge, the hover group its "↺" shows in, and its menu on a right-click or Shift+F10.
pub(super) fn wrap(
    drawn: AnyElement,
    mark: &Mark,
    panel: &SettingsPanel,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    if !mark.modified {
        return drawn;
    }
    let key = mark.row.key;
    let bounds = Rc::clone(&panel.row_bounds);
    div()
        .relative()
        .group(group_name(key))
        .child(drawn)
        .child(
            div()
                .debug_selector(move || format!("modified {key}"))
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(theme::scaled_px(3.))
                .bg(theme::signal()),
        )
        // Where the row is, for its menu to open under it from the keyboard.
        .child(
            canvas(
                move |at, _, _| {
                    bounds.borrow_mut().insert(key, at);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_row_menu(key, Some(event.position), cx);
            }),
        )
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
            if menu_key(&event.keystroke) {
                cx.stop_propagation();
                this.open_row_menu(key, None, cx);
            }
        }))
        .into_any_element()
}

/// What a reset covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    All,
    Page(PageId),
}

impl Scope {
    const fn page(self) -> Option<PageId> {
        match self {
            Self::All => None,
            Self::Page(page) => Some(page),
        }
    }
}

/// The open confirmation: what it resets.
pub(super) struct ResetAsk {
    scope: Scope,
    /// The rows that differ from their defaults as it opened.
    rows: Vec<&'static Row>,
    focus: FocusHandle,
}

/// A reset just done, for its "Undo".
pub(super) struct ResetNote {
    /// The page it was done on (its index), where the line shows.
    page: usize,
    scope: Scope,
    rows: Vec<&'static Row>,
    /// The settings before it.
    before: Box<Settings>,
}

/// General › Settings data › "Reset all to defaults": how many settings differ, and a button
/// that asks first.
pub(super) fn reset_all_row(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let count = registry::changed(p.s, None).len();
    let desc = if count == 0 {
        t!("settings.reset_all_none")
    } else {
        tn!("settings.reset_all_changed", count)
    };
    card(
        Icon::Undo,
        t!("settings.reset_all"),
        Some(desc),
        Button::new(
            "settings-reset-all",
            t!("settings.reset_all_button").into_owned(),
        )
        .in_row()
        .key_stop()
        .disabled(count == 0)
        .track_focus(&p.panel.reset_all_focus)
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.ask_reset(Scope::All, window, cx);
        }))
        .into_any_element(),
    )
}

/// A page's name in the UI language.
fn page_name(page: PageId) -> String {
    t!(PAGES[page.ix()].title).into_owned()
}

/// "Reset this page"'s list: the first few names, then how many more.
fn names(rows: &[&'static Row]) -> String {
    let mut names = rows
        .iter()
        .take(NAMES_SHOWN)
        .map(|row| t!(row.title).into_owned())
        .collect::<Vec<_>>()
        .join(&*t!("settings.reset_names_separator"));
    let more = rows.len().saturating_sub(NAMES_SHOWN);
    if more > 0 {
        names.push_str(&tn!("settings.reset_more", more));
    }
    names
}

impl SettingsPanel {
    /// The "↺" focus of row `key`, made the first time the row is modified.
    pub(super) fn reset_handle(&self, key: &'static str, cx: &mut App) -> FocusHandle {
        self.reset_keys
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| super::stop_handle(cx))
            .clone()
    }

    /// Opens row `key`'s menu: at the pointer (`at`, a right-click) or under the row (the
    /// keyboard). Only a row whose setting differs from the default has one.
    pub(super) fn open_row_menu(
        &mut self,
        key: &'static str,
        at: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = registry::find(key).filter(|r| r.value().is_some()) else {
            return;
        };
        if let Some(bounds) = self.row_bounds.borrow().get(key).copied() {
            self.dropdown_buttons.borrow_mut().insert(ROW_MENU, bounds);
        }
        self.row_menu = Some(row);
        self.dropdown = Some(rows::Dropdown {
            id: ROW_MENU,
            cursor: 0,
            keyboard: at.is_none(),
            options: vec![Rc::new(move |cx: &mut App| reset_row(row, cx))],
            popup: crate::popup::Single::new(),
            at,
        });
        cx.notify();
    }

    /// The open row menu's list, handed to its window (`popup.rs`), and the layer that closes it
    /// on a click outside; `None` while no row menu is open.
    pub(super) fn row_menu_list(&self, ui: &rows::Ui) -> Option<AnyElement> {
        let (open, cursor) = ui.open?;
        if open != ROW_MENU {
            return None;
        }
        let row = self.row_menu?;
        let value = row.value()?;
        let words = registry::with_defaults(|d| (value.words)(d));
        let label = SharedString::from(t!("settings.reset_to", value = words).into_owned());
        let name = SharedString::from(t!(row.title).into_owned());
        let view = ui.view.clone();
        *ui.panel.borrow_mut() = Some(Rc::new(move |_: &mut Window, _: &mut App| {
            let view = view.clone();
            crate::components::Dropdown::new((ROW_MENU, usize::MAX - 1), 1)
                .label(name.clone())
                .min_w(rows::dropdown_min_w())
                .child(
                    crate::components::DropdownOption::new((ROW_MENU, 0_usize), label.clone())
                        .selector("settings-row-menu-reset")
                        .highlighted(cursor == Some(0))
                        .position(0, 1)
                        .on_click(move |_, _, cx| {
                            reset_row(row, cx);
                            rows::set_dropdown(&view, None, cx);
                        }),
                )
                .into_any_element()
        }));
        Some(rows::scrim(ROW_MENU, ui.viewport, ui.view.clone()))
    }

    /// "Reset this page" beside the title, while the page has settings that differ from their
    /// defaults, with how many.
    pub(super) fn page_reset(
        &self,
        page: PageId,
        s: &Settings,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let count = registry::changed(s, Some(page)).len();
        (count > 0).then(|| {
            Button::new(
                "settings-reset-page",
                tn!("settings.reset_page", count).into_owned(),
            )
            .variant(ButtonVariant::Quiet)
            .icon(Icon::Restore)
            .key_stop()
            .track_focus(&self.page_reset_focus)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.ask_reset(Scope::Page(page), window, cx);
            }))
            .into_any_element()
        })
    }

    /// Asks before resetting `scope`; nothing to reset asks nothing.
    pub(super) fn ask_reset(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        let rows = registry::changed(&SettingsStore::global(cx).read(cx).settings, scope.page());
        if rows.is_empty() {
            return;
        }
        self.close_dropdown(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.reset_ask = Some(ResetAsk { scope, rows, focus });
        cx.notify();
    }

    /// Where the keyboard goes back to from a reset of `scope`: the button that asked for it.
    fn reset_opener(&self, scope: Scope) -> FocusHandle {
        match scope {
            Scope::All => self.reset_all_focus.clone(),
            Scope::Page(_) => self.page_reset_focus.clone(),
        }
    }

    /// Esc, Cancel or a press outside: the confirmation fades out, the keyboard goes back.
    fn cancel_reset(&mut self, _: &CancelReset, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ask) = self.reset_ask.take() {
            window.focus(&self.reset_opener(ask.scope), cx);
            Leaving::start(self, ask, |this| &mut this.reset_closing, cx);
            cx.notify();
        }
    }

    /// "Export a backup first": the export goes to Downloads (General › Settings data says where)
    /// and the confirmation closes, to be asked again once the backup is there.
    fn export_before_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_reset(&CancelReset, window, cx);
        cx.emit(SettingsEvent::Export);
    }

    /// "Reset": every setting in scope that differs goes back to its default, and "Undo" takes
    /// the keyboard.
    fn confirm_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self.reset_ask.take() else {
            return;
        };
        let before = SettingsStore::global(cx).read(cx).settings.clone();
        let rows = registry::changed(&before, ask.scope.page());
        registry::with_defaults(|defaults| {
            set(cx, |s| registry::copy_rows(&rows, s, defaults));
        });
        self.reset_note = Some(ResetNote {
            page: self.category,
            scope: ask.scope,
            rows,
            before: Box::new(before),
        });
        window.focus(&self.undo_focus, cx);
        Leaving::start(self, ask, |this| &mut this.reset_closing, cx);
        cx.notify();
    }

    /// "Undo": the settings the reset changed go back to what they were.
    fn undo_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(note) = self.reset_note.take() else {
            return;
        };
        set(cx, |s| registry::copy_rows(&note.rows, s, &note.before));
        window.focus(&self.reset_opener(note.scope), cx);
        cx.notify();
    }

    /// The line under the title after a reset on this page: how many settings, and "Undo".
    pub(super) fn reset_note_line(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = self
            .reset_note
            .as_ref()
            .filter(|note| note.page == self.category)?;
        let text = SharedString::from(tn!("settings.reset_done", note.rows.len()).into_owned());
        Some(
            div()
                .id("settings-reset-note")
                // Read out as it appears.
                .a11y_live(gpui::Role::Status, text.clone())
                .min_h(theme::scaled_px(36.))
                .px(theme::s_12())
                .py(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::wash())
                .child(
                    svg()
                        .path(Icon::Check.path())
                        .flex_none()
                        .size(theme::icon_sm())
                        .text_color(theme::signal()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::fs_12())
                        .child(text),
                )
                .child(
                    Button::new("settings-reset-undo", t!("settings.reset_undo").into_owned())
                        .key_stop()
                        .track_focus(&self.undo_focus)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.undo_reset(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// The confirmation over the page (or one cancelled, fading out), or `None` when closed.
    pub(super) fn reset_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (ask, leaving) = match (&self.reset_ask, &self.reset_closing) {
            (Some(ask), _) => (ask, None),
            (None, Some(ghost)) => (&ghost.value, Some(ghost.id("settings-reset-leave"))),
            (None, None) => return None,
        };
        let count = ask.rows.len();
        let (title, message) = match ask.scope {
            Scope::All => (
                tn!("settings.reset_all_title", count),
                t!("settings.reset_all_message"),
            ),
            Scope::Page(page) => (
                tn!("settings.reset_page_title", count, page = page_name(page)),
                t!("settings.reset_page_message", names = names(&ask.rows)),
            ),
        };
        let dialog = Dialog::new("settings-reset-dialog", title.into_owned())
            .width(DialogWidth::Message)
            .message(message.into_owned())
            .leaving(leaving)
            .key_context(CONTEXT)
            .focus_scope(&ask.focus)
            .on_action(cx.listener(Self::cancel_reset))
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.cancel_reset(&CancelReset, window, cx);
            }))
            .buttons(
                DialogButtons::new(
                    Button::new("settings-reset-cancel", t!("confirm.cancel").into_owned())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.cancel_reset(&CancelReset, window, cx);
                        })),
                    Button::new(
                        "settings-reset-confirm",
                        t!("settings.reset_confirm").into_owned(),
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.confirm_reset(window, cx);
                        },
                    )),
                )
                .child(
                    Button::new(
                        "settings-reset-export",
                        t!("settings.reset_export_first").into_owned(),
                    )
                    .key_stop()
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.export_before_reset(window, cx);
                        },
                    )),
                ),
            );
        Some(dialog.into_any_element())
    }
}
