// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Screen reader support: roles, names and states for the accessibility tree.
//!
//! GPUI builds an AccessKit tree (UI Automation on Windows) from elements that have both an `id`
//! and a `role`. The tree is only built while an assistive technology (Narrator, NVDA, an UIA
//! client) is connected: the adapter turns on at the first `WM_GETOBJECT` and GPUI redraws then.
//! Setting a role is a plain field store, so roles are always set; names that need formatting
//! (a file row's "name, type, size, date") are only computed while [`active`], which [`sync`]
//! records at the start of each window's render. With no client attached this module costs a few
//! field stores per element and nothing else.
//!
//! The helpers are on [`A11yExt`] so call sites stay one line. Only one of the helpers that edit
//! the node directly ([`A11yExt::a11y_node`] and the ones built on it) may be used per element:
//! GPUI keeps a single callback for them.
//!
//! Settings rows name their control through a label scope: [`label_scope`] marks the row's title
//! for the controls drawn after it (a switch, a dropdown), so those don't need the title passed in.

use std::cell::{Cell, RefCell};

use std::rc::Rc;

use gpui::accesskit::{Action, Live, Node, SortDirection};
use gpui::{
    AnyElement, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement, Styled as _, Toggled, Window, canvas, div,
};

thread_local! {
    /// Whether this frame builds an accessibility tree (see [`sync`]).
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Title of the settings row being prepainted, for controls inside it (see [`label_scope`]).
    static SCOPE_LABEL: RefCell<Option<SharedString>> = const { RefCell::new(None) };
    /// That row's second line, read as the control's description (see [`described_scope`]).
    static SCOPE_DESC: RefCell<Option<SharedString>> = const { RefCell::new(None) };
}

/// Records whether `window` is building an accessibility tree this frame. Call first thing in the
/// root view's render; the views it contains render afterwards in the same frame.
pub fn sync(window: &Window) {
    ACTIVE.set(window.is_a11y_active());
    SCOPE_LABEL.set(None);
    SCOPE_DESC.set(None);
}

/// Whether a screen reader or another UIA client is attached (as of this frame).
pub fn active() -> bool {
    ACTIVE.get()
}

/// Accessible name of a list row: the name, then each detail that isn't empty, the way Explorer
/// reads its Details view.
pub fn item_label<S: AsRef<str>>(name: &str, details: &[S]) -> String {
    let mut label = name.to_owned();
    for part in details
        .iter()
        .map(|p| p.as_ref().trim())
        .filter(|p| !p.is_empty())
    {
        label.push_str(", ");
        label.push_str(part);
    }
    label
}

/// Invisible element that makes `label` the name of the unnamed controls drawn after it, up to
/// [`end_label_scope`]. Settings rows put it before their title and control.
pub fn label_scope(label: SharedString) -> impl IntoElement {
    described_scope(label, None)
}

/// [`label_scope`] with the row's second line, which screen readers read as the control's
/// description after its name and state (#322).
pub fn described_scope(label: SharedString, desc: Option<SharedString>) -> impl IntoElement {
    canvas(
        move |_, _, _| {
            if active() {
                SCOPE_LABEL.set(Some(label));
                SCOPE_DESC.set(desc);
            }
        },
        |_, (), _, _| {},
    )
    // Out of the flow, so it adds no gap to the row.
    .absolute()
}

/// Ends a [`label_scope`].
pub fn end_label_scope() -> impl IntoElement {
    canvas(
        |_, _, _| {
            SCOPE_LABEL.set(None);
            SCOPE_DESC.set(None);
        },
        |_, (), _, _| {},
    )
    .absolute()
}

/// `row` holding what `fill` puts in it, read as one whole: its title and second line anywhere on
/// it ([`row_words`], as the element `id`; without one they aren't text of their own), and the
/// control in it named after them ([`described_scope`]). The words must be plain text in the row.
pub fn read_row(
    row: Div,
    id: Option<SharedString>,
    title: &SharedString,
    desc: Option<SharedString>,
    fill: impl FnOnce(Div) -> Div,
) -> Div {
    let row = row.relative();
    if !active() {
        return fill(row);
    }
    let words = id.map(|id| row_words(id, title, desc.as_deref()));
    fill(
        row.children(words)
            .child(described_scope(title.clone(), desc)),
    )
    .child(end_label_scope())
}

/// A row's title and second line as one text a screen reader reaches, as large as the row (which
/// is `relative`) and, put in first, under everything else in it: read with the pointer anywhere
/// on the row but on its control, and moving by text (#2190).
pub fn row_words(id: impl Into<ElementId>, title: &str, desc: Option<&str>) -> AnyElement {
    let spoken = match desc {
        Some(desc) => format!("{title}\n{desc}"),
        None => title.to_owned(),
    };
    div()
        .id(id)
        .absolute()
        .inset_0()
        .a11y_text_only(move || spoken)
        .into_any_element()
}

/// `text` as a screen reader reaches it, with the pointer on it or moving by text: for what no
/// control's name says (a heading, a state, a note). Plain text while none is attached.
pub fn readable(id: impl Into<ElementId>, text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    if !active() {
        return text.into_any_element();
    }
    let spoken = text.clone();
    div()
        .id(id)
        // Value only: a name would be the control's name twice (the switch, the dropdown).
        .a11y_text_only(move || spoken.to_string())
        .child(text)
        .into_any_element()
}

/// The current [`label_scope`] label, if any (read while prepainting).
pub(crate) fn scope_label() -> Option<SharedString> {
    SCOPE_LABEL.with_borrow(Clone::clone)
}

/// Names `node` after the current scope, with its description when it has one.
pub(crate) fn name_from_scope(node: &mut Node) {
    if let Some(label) = scope_label() {
        node.set_label(label.to_string());
    }
    if let Some(desc) = SCOPE_DESC.with_borrow(Clone::clone) {
        node.set_description(desc.to_string());
    }
}

/// Names a button in a settings row "row title, button text", with the row's description (see
/// [`A11yExt::a11y_row_button`]).
pub(crate) fn name_row_button(node: &mut Node, text: &str) {
    if let Some(label) = scope_label() {
        node.set_label(format!("{label}, {text}"));
    }
    if let Some(desc) = SCOPE_DESC.with_borrow(Clone::clone) {
        node.set_description(desc.to_string());
    }
}

/// Accessibility builders for stateful elements (anything with an `id`).
pub trait A11yExt: StatefulInteractiveElement + Sized {
    /// Role and name. The name is only stored while a client is attached.
    #[must_use]
    fn a11y(self, role: Role, label: impl Into<SharedString>) -> Self {
        let this = self.role(role);
        if active() {
            this.aria_label(label)
        } else {
            this
        }
    }

    /// Role and a name that takes work to build: `label` only runs while a client is attached.
    #[must_use]
    fn a11y_lazy(self, role: Role, label: impl FnOnce() -> String) -> Self {
        let this = self.role(role);
        if active() {
            this.aria_label(label())
        } else {
            this
        }
    }

    /// A button named by its tooltip or text.
    #[must_use]
    fn a11y_button(self, label: impl Into<SharedString>) -> Self {
        self.a11y(Role::Button, label)
    }

    /// A button in a settings row, read as "row title, button text" ("What's new, View"): the
    /// text alone ("View", "Install") doesn't say what it acts on (#322).
    #[must_use]
    fn a11y_row_button(self, text: SharedString) -> Self {
        self.a11y_button(text.clone())
            .a11y_node(move |node| name_row_button(node, &text))
    }

    /// Text in a labelled row ("Size", "3 B"), read as "Size, 3 B" (#322).
    #[must_use]
    fn a11y_row_text(self, text: SharedString) -> Self {
        // AccessKit reads a label's text from its value, not its name.
        self.a11y(Role::Label, text.clone()).a11y_node(move |node| {
            let spoken = match scope_label() {
                Some(label) => format!("{label}, {text}"),
                None => text.to_string(),
            };
            node.set_label(spoken.clone());
            node.set_value(spoken);
        })
    }

    /// A line of text a screen reader can read (What's new's notes). Only while a client is
    /// attached.
    #[must_use]
    fn a11y_text(self, text: impl FnOnce() -> String) -> Self {
        if !active() {
            return self;
        }
        // AccessKit reads a label's text from its value, not its name.
        let text = text();
        self.a11y(Role::Label, text.clone())
            .a11y_node(move |node| node.set_value(text))
    }

    /// Text a screen reader reaches that is only the text: a label node with the text as its value
    /// and no name, so it never shares a name with a control that the same words name (a settings
    /// row's title and its switch). Only while a client is attached.
    #[must_use]
    fn a11y_text_only(self, text: impl FnOnce() -> String) -> Self {
        if !active() {
            return self;
        }
        let text = text();
        self.role(Role::Label)
            .a11y_node(move |node| node.set_value(text))
    }

    /// A button that can be off or on (preview pane, split view).
    #[must_use]
    fn a11y_toggle(self, label: impl Into<SharedString>, on: bool) -> Self {
        self.a11y(Role::Button, label).aria_toggled(toggled(on))
    }

    /// Edits the node directly, for properties the element API doesn't cover. Runs only while a
    /// client is attached; one per element (see the module docs).
    #[must_use]
    fn a11y_node(self, edit: impl FnOnce(&mut Node) + 'static) -> Self {
        if active() {
            self.a11y_synthetic_children(move |builder| edit(builder.parent_node()))
        } else {
            self
        }
    }

    /// A control that can't be used right now.
    #[must_use]
    fn a11y_disabled(self, disabled: bool) -> Self {
        if disabled {
            self.a11y_node(Node::set_disabled)
        } else {
            self
        }
    }

    /// A menu command, greyed out unless `enabled`; `checked` adds the check state and
    /// `highlighted` reports it as focused while its menu has keyboard focus.
    #[must_use]
    fn a11y_menu_item(
        self,
        label: impl Into<SharedString>,
        enabled: bool,
        checked: bool,
        highlighted: bool,
    ) -> Self {
        let mut this = self.a11y(Role::MenuItem, label).a11y_disabled(!enabled);
        if checked {
            this = this.aria_toggled(Toggled::True);
        }
        if highlighted {
            this = this.aria_active_descendant();
        }
        this
    }

    /// A settings switch, named by the row it sits in.
    #[must_use]
    fn a11y_switch(self, on: bool) -> Self {
        self.role(Role::Switch)
            .aria_toggled(toggled(on))
            .a11y_node(name_from_scope)
    }

    /// A dropdown showing `value`, named by the row it sits in.
    #[must_use]
    fn a11y_combo(self, value: impl Into<SharedString>, open: bool) -> Self {
        let this = self.role(Role::ComboBox).aria_expanded(open);
        if !active() {
            return this;
        }
        this.aria_value(value).a11y_node(name_from_scope)
    }

    /// A dropdown named `label` showing `value` (outside settings rows, which name it themselves).
    #[must_use]
    fn a11y_combo_named(
        self,
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        open: bool,
    ) -> Self {
        let this = self.a11y(Role::ComboBox, label).aria_expanded(open);
        if active() {
            this.aria_value(value)
        } else {
            this
        }
    }

    /// A message that is read out when it appears or changes, without moving focus (toasts).
    /// [`Role::Alert`] interrupts; anything else waits for the reader to finish.
    #[must_use]
    fn a11y_live(self, role: Role, label: impl Into<SharedString>) -> Self {
        let live = if role == Role::Alert {
            Live::Assertive
        } else {
            Live::Polite
        };
        self.a11y(role, label)
            .a11y_node(move |node| node.set_live(live))
    }

    /// Reads `text` out whenever it changes, through an invisible status line inside this element.
    /// For lists driven from a text field (Ctrl+T): focus stays in the field, so moving the
    /// highlight wouldn't be heard otherwise.
    #[must_use]
    fn a11y_announce(self, text: impl FnOnce() -> Option<String>) -> Self {
        self.a11y_announce_each(0, text)
    }

    /// [`Self::a11y_announce`], read out again for every new `turn` even when the text is the same
    /// (a button pressed twice): each turn is a line of its own, and a new line is always read.
    #[must_use]
    fn a11y_announce_each(self, turn: usize, text: impl FnOnce() -> Option<String>) -> Self {
        if !active() {
            return self;
        }
        let Some(text) = text() else {
            return self;
        };
        self.a11y_synthetic_children(move |builder| {
            let mut node = Node::new(Role::Status);
            node.set_label(text);
            node.set_live(Live::Polite);
            let id = builder.synthetic_node_id(("announce", turn));
            builder.push_child(id, node);
        })
    }

    /// A progress bar at `fraction` (0 to 1), or busy with no known end.
    #[must_use]
    fn a11y_progress(self, fraction: Option<f32>) -> Self {
        let this = self.role(Role::ProgressIndicator);
        match fraction {
            Some(f) => this
                .aria_min_numeric_value(0.)
                .aria_max_numeric_value(100.)
                .aria_numeric_value((f64::from(f) * 100.).round()),
            None => this,
        }
    }

    /// A list with several selectable items: `count` items in all (rows outside the view are not
    /// drawn, so the count is given rather than counted).
    #[must_use]
    fn a11y_list(self, label: impl FnOnce() -> String, count: usize) -> Self {
        self.a11y_lazy(Role::ListBox, label)
            .aria_size_of_set(count)
            .a11y_node(Node::set_multiselectable)
    }

    /// Item `ix` of an [`a11y_list`](Self::a11y_list). `cursor` reports it as focused while the
    /// list has keyboard focus, so arrow keys read the item under the cursor.
    #[must_use]
    fn a11y_item(
        self,
        ix: usize,
        selected: bool,
        cursor: bool,
        label: impl FnOnce() -> String,
    ) -> Self {
        let this = self
            .a11y_lazy(Role::ListBoxOption, label)
            .aria_selected(selected)
            .aria_position_in_set(ix);
        if cursor {
            this.aria_active_descendant()
        } else {
            this
        }
    }

    /// A row of a tree drawn as a flat list of rows: names its node `key` (for the rows under it,
    /// when it has some) and puts it under the row named `parent`. NVDA counts a tree item's level
    /// from the tree items it sits under, not from `aria_level`, so flat rows were all "level 1"
    /// (#322). Only while a client is attached.
    #[must_use]
    fn a11y_tree_row(self, key: Option<&SharedString>, parent: Option<&SharedString>) -> Self {
        if !active() {
            return self;
        }
        let this = match key {
            Some(key) => self.a11y_key(key.clone()),
            None => self,
        };
        match parent {
            Some(parent) => this.a11y_parent(parent.clone()),
            None => this,
        }
    }

    /// Runs `act` when a screen reader asks to click this element (Enter on it, UIA Invoke, or
    /// Select on a tree item). Without it GPUI clicks where the element is drawn, which misses an
    /// element scrolled out of its area: a sidebar row out of sight couldn't be opened (#322).
    #[must_use]
    fn a11y_on_click(self, act: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_a11y_action(Action::Click, move |_, window, cx| act(window, cx))
    }

    /// Runs `set` with the state asked for when a screen reader expands or collapses this
    /// element (the element reports the state with `aria_expanded`).
    #[must_use]
    fn a11y_on_expand(self, set: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        let set = Rc::new(set);
        let collapse = Rc::clone(&set);
        self.on_a11y_action(Action::Expand, move |_, window, cx| set(true, window, cx))
            .on_a11y_action(Action::Collapse, move |_, window, cx| {
                collapse(false, window, cx);
            })
    }

    /// Something that opens and closes (a menu button, a dropdown, a section), now `open`: reports
    /// the state and lets a screen reader open or close it by running `toggle` on `view`.
    /// AccessKit offers an element with an expanded state only Expand and Collapse, not Click,
    /// and GPUI has no default for those: without this, Narrator's Enter did nothing (#322).
    #[must_use]
    fn a11y_open_close<V: 'static>(
        self,
        open: bool,
        view: gpui::WeakEntity<V>,
        toggle: impl Fn(&mut V, &mut Window, &mut gpui::Context<V>) + 'static,
    ) -> Self {
        let toggle = Rc::new(toggle);
        self.aria_expanded(open)
            .a11y_on_expand(move |want, window, cx| {
                if want != open {
                    let toggle = Rc::clone(&toggle);
                    let _ = view.update(cx, |v, cx| toggle(v, window, cx));
                }
            })
    }

    /// A column header, with the sort direction when the list is sorted by it.
    #[must_use]
    fn a11y_column_header(self, label: impl Into<SharedString>, sorted: Option<bool>) -> Self {
        let this = self.a11y(Role::ColumnHeader, label);
        match sorted {
            Some(ascending) => this.a11y_node(move |node| {
                node.set_sort_direction(if ascending {
                    SortDirection::Ascending
                } else {
                    SortDirection::Descending
                });
            }),
            None => this,
        }
    }
}

impl<E: StatefulInteractiveElement> A11yExt for E {}

/// Off or on as AccessKit's toggle state.
pub const fn toggled(on: bool) -> Toggled {
    if on { Toggled::True } else { Toggled::False }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_labels_skip_missing_details() {
        assert_eq!(
            item_label("notes.txt", &["Text Document", "", "1.2 KB"]),
            "notes.txt, Text Document, 1.2 KB"
        );
        assert_eq!(item_label("Photos", &[" ", ""]), "Photos");
    }

    /// A window's frame builds names only once a screen reader is connected to it.
    #[gpui::test]
    fn activity_follows_sync_state(cx: &mut gpui::TestAppContext) {
        let cx = crate::components::testing::open(cx, || gpui::div().into_any_element());
        assert!(!active(), "no screen reader yet");
        cx.simulate_a11y_activation();
        crate::components::testing::redraw(cx);
        assert!(active(), "the frame after one connects");
    }
}
