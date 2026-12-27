// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Sort button of the bin's command bar, and the bar from the keyboard (#1042).
//!
//! The Icons view has no column headers, as a folder's has none: the button beside the view
//! switcher sorts it, with the flyout a folder's Sort button opens (`explorer/sort_flyout.rs`),
//! offering the bin's own columns. As in a folder it is there in Details too, where it does what
//! the headers do. The flyout stays open, so a column and a direction can be picked in a row;
//! clicking outside or Esc closes it.
//!
//! The bar is a stop of F6, as a folder's row of buttons is (`explorer/toolbar.rs`): Left and
//! Right go between its buttons, Space and Enter press the one the keyboard is on, Esc goes back
//! to the items. While the keyboard is in the bar or in the flyout, the items' own keys are off.

use gpui::{
    AnyElement, ClickEvent, Context, FocusHandle, KeyDownEvent, ScrollHandle, Window, prelude::*,
};
use rust_i18n::t;

use super::{Column, RecycleBin};
use crate::a11y::A11yExt as _;
use crate::explorer::{
    ChoiceRow, FLYOUT_W, FlyoutChoice, FlyoutKeys, Looks, SORT_BUTTON, ToolbarKeys, Track,
    around_rows, column_track, columns_width, direction_track, flyout_step, panel_width,
    sort_control, sort_dialog, sort_heading, surface,
};
use crate::motion::Leaving;

/// A choice in the flyout.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SortPick {
    /// Ascending (`true`) or descending.
    Order(bool),
    By(Column),
}

impl FlyoutChoice for SortPick {
    fn track(self) -> Option<Track> {
        Some(match self {
            Self::Order(_) => Track::Direction,
            Self::By(_) => Track::Columns,
        })
    }
}

impl SortPick {
    /// The choices, in the order the keyboard goes through them.
    const ALL: [Self; 6] = [
        Self::Order(true),
        Self::Order(false),
        Self::By(Column::Name),
        Self::By(Column::From),
        Self::By(Column::Deleted),
        Self::By(Column::Size),
    ];

    /// Where it is among [`Self::ALL`].
    fn place(self) -> Option<usize> {
        Self::ALL.iter().position(|pick| *pick == self)
    }

    /// Where it is among the flyout's rows, to scroll it into view: the directions are beside the
    /// heading, the columns under it.
    const fn row(self) -> usize {
        match self {
            Self::Order(_) => 0,
            Self::By(_) => 1,
        }
    }

    /// The flyout's columns.
    fn columns() -> impl Iterator<Item = Column> {
        Self::ALL.into_iter().filter_map(|pick| match pick {
            Self::By(column) => Some(column),
            Self::Order(_) => None,
        })
    }
}

/// The flyout's own state: whether it is open, its fade out, and its keys.
pub(super) struct SortFlyout {
    open: bool,
    /// Just closed and fading out.
    closing: Option<Leaving<()>>,
    /// Where its rows are scrolled to, in a window too low for them.
    scroll: ScrollHandle,
    keys: FlyoutKeys,
}

impl SortFlyout {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            open: false,
            closing: None,
            scroll: ScrollHandle::new(),
            keys: FlyoutKeys::new(focus),
        }
    }
}

impl RecycleBin {
    /// Whether the keyboard is in the command bar (F6, `workspace/sidebar_keys.rs`).
    pub(crate) fn bar_held(&self, window: &Window) -> bool {
        self.bar.focus.is_focused(window)
    }

    /// F6: the keyboard goes to the command bar, on its first button.
    pub(crate) fn focus_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bar.enter(window, cx);
        cx.notify();
    }

    /// Whether the keyboard is in the command bar or its flyout, where the items' keys are off.
    pub(super) fn keys_in_bar(&self, window: &Window) -> bool {
        self.bar_held(window) || self.sort_flyout.keys.held(window)
    }

    /// The command bar, whose buttons are recorded as they are built while it has the keyboard.
    pub(super) fn render_bar(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let held = self.bar_held(window);
        self.bar
            .begin(held, held && window.last_input_was_keyboard());
        let bar = self.render_commands(window, cx);
        if self.bar.end() {
            window.request_animation_frame();
        }
        let this = cx.entity().downgrade();
        // Only while F6 put the keyboard here, so a click leaves it where it was.
        bar.when(held, |d| {
            d.key_context("Toolbar")
                .track_focus(&self.bar.focus)
                .on_key_down(cx.listener(Self::bar_key))
                .on_click(move |event, window, cx| {
                    ToolbarKeys::press(&this, |bin| &bin.bar, event, window, cx);
                })
        })
    }

    /// The arrows, Home and End in the bar; Escape goes back to the items.
    fn bar_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                if !self.close_sort(cx) {
                    window.focus(&self.focus, cx);
                }
            }
            key => {
                if !self.bar.step(key) {
                    return;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The Sort button with the open flyout under it, as a folder's.
    pub(super) fn render_sort(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let flyout = &self.sort_flyout;
        let panel =
            (flyout.open || flyout.closing.is_some()).then(|| self.render_sort_panel(window, cx));
        sort_control(
            self.sort.1,
            (flyout.open, flyout.closing.as_ref()),
            |this: &mut Self, window, cx| {
                this.toggle_sort(cx);
                this.leave_sort(window, cx);
            },
            Self::toggle_sort_by_key,
            panel,
            window,
            cx,
        )
    }

    fn render_sort_panel(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let keys = &self.sort_flyout.keys;
        let looks = Looks {
            on: &|pick: SortPick| self.sorted_so(pick),
            mark: &|pick: SortPick| keys.mark(pick.place(), window),
        };
        let columns = columns_width(SortPick::columns().map(Column::label), window);
        let width = panel_width(columns, FLYOUT_W);
        let cells = SortPick::columns().map(|column| ChoiceRow {
            id: ("sort-by", column as usize).into(),
            selector: format!("sort-by-{}", column.key()),
            label: column.label(),
            choice: SortPick::By(column),
        });
        // Where each is among them: `SortPick::row`.
        let rows = vec![
            sort_heading(direction_track(
                [true, false].map(SortPick::Order),
                &looks,
                Self::pick_sort,
                cx,
            )),
            column_track(
                "sort-columns",
                cells,
                width - around_rows(),
                &looks,
                Self::pick_sort,
                window,
                cx,
            )
            .a11y(gpui::Role::Group, t!("settings.sort_by"))
            .into_any_element(),
        ];
        let scroll = &self.sort_flyout.scroll;
        sort_dialog()
            // Only while it has the keyboard: otherwise a click in it would take the focus.
            .when(self.sort_flyout.open && keys.held(window), |d| {
                d.track_focus(&keys.focus)
                    .on_key_down(cx.listener(Self::sort_key))
                    .on_click(cx.listener(Self::sort_press))
            })
            .child(surface("sort-flyout", width, scroll, rows, window))
            .into_any_element()
    }

    /// Whether `pick` is in use.
    fn sorted_so(&self, pick: SortPick) -> bool {
        match pick {
            SortPick::Order(ascending) => self.sort.1 == ascending,
            SortPick::By(column) => self.sort.0 == column,
        }
    }

    /// A choice picked: a column sorts as its header's click does, and a direction keeps the
    /// column.
    fn pick_sort(&mut self, pick: SortPick, _: &mut Window, cx: &mut Context<Self>) {
        match pick {
            SortPick::By(column) => self.set_sort(column, cx),
            SortPick::Order(ascending) => {
                if self.sort.1 != ascending {
                    self.sort_as((self.sort.0, ascending), cx);
                }
            }
        }
    }

    /// Opens or closes the flyout.
    fn toggle_sort(&mut self, cx: &mut Context<Self>) {
        if !self.close_sort(cx) {
            let flyout = &mut self.sort_flyout;
            flyout.open = true;
            flyout.closing = None;
            flyout.scroll = ScrollHandle::new();
            cx.notify();
        }
    }

    /// Closes the flyout (it fades out); returns whether it was open.
    pub(super) fn close_sort(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.sort_flyout.open) {
            return false;
        }
        Leaving::start(self, (), |this| &mut this.sort_flyout.closing, cx);
        cx.notify();
        true
    }

    /// The flyout closed: if it had the keyboard, that goes back where it was.
    fn leave_sort(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &mut self.sort_flyout.keys;
        if keys.leave(SORT_BUTTON, &mut self.bar, window, cx) {
            cx.notify();
        }
    }

    /// Opens or closes the flyout from the keyboard or a screen reader: open, it takes the focus
    /// on the column sorted by.
    fn toggle_sort_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sort(cx);
        if !self.sort_flyout.open {
            self.leave_sort(window, cx);
            return;
        }
        let by = SortPick::By(self.sort.0);
        let at = by.place().unwrap_or(0);
        self.sort_flyout.keys.enter(at, &self.bar, window, cx);
        self.sort_flyout.scroll.scroll_to_item(by.row());
        cx.notify();
    }

    /// Keys in the flyout while it has the keyboard, as in a folder's.
    fn sort_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &event.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" && !m.shift {
            self.close_sort(cx);
            self.leave_sort(window, cx);
            cx.stop_propagation();
            return;
        }
        let at = self.sort_flyout.keys.at;
        let on = |pick: SortPick| self.sorted_so(pick);
        let Some(to) = flyout_step(&SortPick::ALL, at, (key, m.shift), &on) else {
            return;
        };
        self.sort_flyout.keys.at = to;
        self.sort_flyout
            .scroll
            .scroll_to_item(SortPick::ALL[to].row());
        cx.stop_propagation();
        cx.notify();
    }

    /// Space or Enter in the flyout while it has the keyboard (a keyboard click, which GPUI gives
    /// the focused element): picks the choice the keyboard is on.
    fn sort_press(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event, ClickEvent::Keyboard(_))
            && let Some(&pick) = SortPick::ALL.get(self.sort_flyout.keys.at)
        {
            self.pick_sort(pick, window, cx);
        }
    }
}
