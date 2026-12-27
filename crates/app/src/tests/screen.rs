// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the user is shown, read and pressed the way a screen reader does: the window's
//! accessibility tree as AccessKit builds it (`simulate_a11y_activation`, from Arke's patch of
//! gpui-pre's test platform, see third_party/README.md).
//!
//! Prefer it to a `*_for_test` hook on the view. A label read here is what the user hears, and a
//! control pressed here runs its real handler, so a test written this way checks the window as it
//! is used, not the view's insides.

use gpui::{AccessibleAction, VisualTestContext};
use serde_json::Value;

/// Connects a screen reader to the window, so it builds its accessibility tree from then on.
pub(crate) fn connect(cx: &mut VisualTestContext) {
    cx.simulate_a11y_activation();
}

/// One frame of the window's accessibility tree.
pub(crate) struct Screen(Value);

impl Screen {
    /// The tree as the window draws it now. The window is drawn a few times first, so what the
    /// last action changed is in it.
    pub(crate) fn read(cx: &mut VisualTestContext) -> Self {
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        let json = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("the tree is built once a screen reader is connected (screen::connect)");
        Self(serde_json::from_str(&json).unwrap())
    }

    /// Every node, in no particular order.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = Node<'_>> {
        self.0["nodes"]
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::values)
            .map(|value| Node {
                screen: self,
                value,
            })
    }

    /// The node labelled `name`, if one is shown.
    pub(crate) fn find(&self, name: &str) -> Option<Node<'_>> {
        self.nodes().find(|n| n.label() == name)
    }

    /// The node labelled `name`; the test fails, listing what is shown, when there is none.
    pub(crate) fn named(&self, name: &str) -> Node<'_> {
        self.find(name).unwrap_or_else(|| {
            let mut shown: Vec<String> = self
                .nodes()
                .filter(|n| !n.label().is_empty())
                .map(|n| format!("{} {:?}", n.role(), n.label()))
                .collect();
            shown.sort();
            panic!("nothing named {name:?} is shown; shown: {shown:#?}")
        })
    }

    /// The nodes with `role` (`"Button"`, `"ListBoxOption"`, `"MenuItem"`, ...), in no
    /// particular order.
    pub(crate) fn with_role<'a>(&'a self, role: &'a str) -> impl Iterator<Item = Node<'a>> {
        self.nodes().filter(move |n| n.role() == role)
    }

    /// The labels of the nodes with `role`, sorted.
    pub(crate) fn labels(&self, role: &str) -> Vec<String> {
        let mut labels: Vec<String> = self.with_role(role).map(|n| n.label().to_owned()).collect();
        labels.sort();
        labels
    }

    /// What a screen reader reads as focused: the active item of a list or tree, else the
    /// focused element.
    pub(crate) fn focused(&self) -> Option<Node<'_>> {
        let key = self.0["active_descendant_focus"]
            .as_str()
            .or_else(|| self.0["gpui_focus"].as_str())?;
        self.by_key(key)
    }

    /// The element that has the keyboard focus itself: the list, tree or row of buttons whose
    /// active item [`Self::focused`] reads, else the same node as that.
    pub(crate) fn focus_holder(&self) -> Option<Node<'_>> {
        self.by_key(self.0["gpui_focus"].as_str()?)
    }

    /// Every node in the order the window draws them, from its root down.
    pub(crate) fn in_order(&self) -> Vec<Node<'_>> {
        let Some(root) = self.0["root"].as_str().and_then(|key| self.by_key(key)) else {
            return Vec::new();
        };
        let mut all = vec![root];
        all.extend(root.descendants());
        all
    }

    /// The whole tree, for what the helpers don't cover.
    pub(crate) const fn json(&self) -> &Value {
        &self.0
    }

    fn by_key(&self, key: &str) -> Option<Node<'_>> {
        let value = self.0["nodes"].get(key)?;
        Some(Node {
            screen: self,
            value,
        })
    }
}

/// A node of a [`Screen`].
#[derive(Clone, Copy)]
pub(crate) struct Node<'a> {
    screen: &'a Screen,
    value: &'a Value,
}

impl<'a> Node<'a> {
    fn aria(&self, key: &str) -> &'a Value {
        &self.value["aria"][key]
    }

    fn text(&self, key: &str) -> &'a str {
        self.aria(key).as_str().unwrap_or_default()
    }

    pub(crate) fn role(&self) -> &'a str {
        self.text("role")
    }

    pub(crate) fn label(&self) -> &'a str {
        self.text("label")
    }

    pub(crate) fn value(&self) -> &'a str {
        self.text("value")
    }

    pub(crate) fn description(&self) -> &'a str {
        self.text("description")
    }

    /// Selected, for a tab, a list item or a tree item; `None` when it can't be.
    pub(crate) fn selected(&self) -> Option<bool> {
        self.aria("selected").as_bool()
    }

    /// Open, for a menu button, a section or a tree item; `None` when it can't be.
    pub(crate) fn expanded(&self) -> Option<bool> {
        self.aria("expanded").as_bool()
    }

    /// On or off, for a check box, a switch or a toggle button (`"True"`, `"False"`, `"Mixed"`);
    /// `None` when it isn't one.
    pub(crate) fn toggled(&self) -> Option<&'a str> {
        self.aria("toggled").as_str()
    }

    /// The actions a screen reader can take on it (`"Click"`, `"Expand"`, `"Focus"`, ...).
    pub(crate) fn actions(&self) -> Vec<&'a str> {
        self.aria("on_action")
            .as_array()
            .map_or_default(|a| a.iter().filter_map(Value::as_str).collect())
    }

    /// Its children, in order.
    pub(crate) fn children(&self) -> Vec<Self> {
        self.value["children"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|key| self.screen.by_key(key))
            .collect()
    }

    /// Everything under it, depth first, in order.
    pub(crate) fn descendants(&self) -> Vec<Self> {
        let mut found = Vec::new();
        for child in self.children() {
            found.push(child);
            found.extend(child.descendants());
        }
        found
    }

    /// The node it sits under; `None` for the window's root.
    pub(crate) fn parent(&self) -> Option<Self> {
        let id = self.id();
        self.screen
            .nodes()
            .find(|n| n.children().iter().any(|c| c.id() == id))
    }

    /// The nodes it sits under, nearest first.
    pub(crate) fn ancestors(&self) -> Vec<Self> {
        let mut found = Vec::new();
        let mut at = *self;
        while let Some(parent) = at.parent() {
            found.push(parent);
            at = parent;
        }
        found
    }

    /// The id of the element it was made from, as GPUI prints it (`Name("rows")`,
    /// `NamedInteger("tab", 3)`); empty when unknown.
    pub(crate) fn element(&self) -> &'a str {
        self.value["element_id"].as_str().unwrap_or_default()
    }

    /// Whether it was made from an element with the id `id`, or `(id, n)`.
    pub(crate) fn made_as(&self, id: &str) -> bool {
        self.element().contains(&format!("{id:?}"))
    }

    /// Where the element was made, for failure messages.
    pub(crate) fn source(&self) -> &'a str {
        self.value["source_location"].as_str().unwrap_or("?")
    }

    /// The raw node, for what the helpers don't cover.
    pub(crate) const fn json(&self) -> &'a Value {
        self.value
    }

    pub(crate) fn id(&self) -> accesskit::NodeId {
        accesskit::NodeId(
            self.value["accesskit_id"]
                .as_str()
                .and_then(|id| id.parse().ok())
                .expect("every node has an AccessKit id"),
        )
    }
}

/// Does what a screen reader does with `action` on the control labelled `name`, then lets the
/// window settle.
pub(crate) fn act(cx: &mut VisualTestContext, name: &str, action: AccessibleAction) {
    let id = Screen::read(cx).named(name).id();
    cx.simulate_a11y_action(id, action);
    cx.run_until_parked();
}

/// Presses the control labelled `name`, as a screen reader's "click" does.
pub(crate) fn click(cx: &mut VisualTestContext, name: &str) {
    act(cx, name, AccessibleAction::Click);
}

/// Opens the menu button, section or tree item labelled `name`.
pub(crate) fn expand(cx: &mut VisualTestContext, name: &str) {
    act(cx, name, AccessibleAction::Expand);
}

/// Closes the menu button, section or tree item labelled `name`.
pub(crate) fn collapse(cx: &mut VisualTestContext, name: &str) {
    act(cx, name, AccessibleAction::Collapse);
}

/// The helpers read and press what the window shows.
#[gpui::test]
fn the_screen_reads_and_presses_the_window(cx: &mut gpui::TestAppContext) {
    use super::*;

    let fs = FakeFs::new();
    fs.insert_many(r"C:\w", 3);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\w");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\w"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    connect(cx);

    let screen = Screen::read(cx);
    assert_eq!(screen.with_role("ListBoxOption").count(), 3, "the rows");
    let list = screen
        .with_role("ListBox")
        .find(|l| l.descendants().iter().any(|n| n.role() == "ListBoxOption"))
        .expect("the rows are in a list");
    assert!(!list.label().is_empty(), "the list is named");

    click(cx, "Split into two panes");
    assert_eq!(ws.update(cx, |ws, cx| all_pane_paths(ws, cx))[0].len(), 2);

    expand(cx, "View options");
    assert_eq!(
        Screen::read(cx).named("View options").expanded(),
        Some(true)
    );
    collapse(cx, "View options");
    assert_eq!(
        Screen::read(cx).named("View options").expanded(),
        Some(false)
    );
}

/// Each fact of a node is read from the field AccessKit's tree gives it.
#[test]
fn a_node_reads_its_facts_from_the_tree() {
    let screen = Screen(serde_json::json!({
        "root": "1",
        "gpui_focus": "2",
        "nodes": {
            "1": {
                "accesskit_id": "11",
                "source_location": "list.rs:1",
                "children": ["2", "3"],
                "aria": {"role": "ListBox", "label": "Items"},
            },
            "2": {
                "accesskit_id": "12",
                "aria": {
                    "role": "ListBoxOption", "label": "b", "selected": true,
                    "value": "2 KB", "description": "a file", "on_action": ["Click", "Focus"],
                },
            },
            "3": {
                "accesskit_id": "13",
                "children": ["4"],
                "aria": {"role": "ListBoxOption", "label": "a", "selected": false, "expanded": false},
            },
            "4": {
                "accesskit_id": "14",
                "aria": {"role": "CheckBox", "label": "Hidden", "toggled": "True"},
            },
        },
    }));
    assert_eq!(screen.labels("ListBoxOption"), ["a", "b"]);
    let list = screen.named("Items");
    assert_eq!(list.source(), "list.rs:1");
    assert_eq!(list.id(), accesskit::NodeId(11));
    let labels = |nodes: Vec<Node<'_>>| {
        nodes
            .iter()
            .map(|n| n.label().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(list.children()), ["b", "a"]);
    assert_eq!(labels(list.descendants()), ["b", "a", "Hidden"]);
    assert_eq!(labels(screen.in_order()), ["Items", "b", "a", "Hidden"]);

    let b = screen.focused().expect("the focused node");
    assert_eq!(
        (b.label(), b.value(), b.description()),
        ("b", "2 KB", "a file")
    );
    assert_eq!(
        (b.selected(), b.expanded(), b.toggled()),
        (Some(true), None, None)
    );
    assert_eq!(b.actions(), ["Click", "Focus"]);
    assert_eq!(b.json()["accesskit_id"], "12");

    let a = screen.named("a");
    assert_eq!((a.selected(), a.expanded()), (Some(false), Some(false)));
    assert_eq!(screen.named("Hidden").toggled(), Some("True"));
    assert!(screen.find("Missing").is_none());
    assert_eq!(
        screen.json()["nodes"].as_object().map(serde_json::Map::len),
        Some(4)
    );
}
