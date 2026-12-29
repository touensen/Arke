// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The keys that go through a list of items: the arrows, Page Up and Page Down, Home and End, alone
//! or with Shift or Ctrl. A list says what a key does to its cursor ([`on_steps`]) and how its
//! items lie ([`Lines`]); which key is which, and where it goes, is the same for all of them.

use gpui::{App, Context, InteractiveElement, KeyBinding, Window};

use super::{
    CursorFirst, CursorLast, CursorLeft, CursorNext, CursorPrev, CursorRight, ExtendFirst,
    ExtendLast, ExtendLeft, ExtendNext, ExtendPageDown, ExtendPageUp, ExtendPrev, ExtendRight,
    MoveLeft, MoveRight, SelectFirst, SelectLast, SelectNext, SelectPageDown, SelectPageUp,
    SelectPrev, ToggleCursor,
};

/// Where a key takes the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Up: a line up.
    Prev,
    /// Down: a line down.
    Next,
    /// Left, where items lie beside each other: the item before.
    Left,
    /// Right: the item after.
    Right,
    PageUp,
    PageDown,
    First,
    Last,
}

/// What a key does with the selection when its step lands on an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Landing {
    /// Selects only the item.
    Select,
    /// Shift: extends the selection to the item.
    Extend,
    /// Ctrl: leaves the selection as it is.
    Cursor,
}

/// How the items of a list lie in it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lines {
    /// How many items there are.
    pub(crate) len: usize,
    /// How many are on a line: more than one where they are tiles.
    pub(crate) across: usize,
    /// How many lines a screen shows.
    pub(crate) page: usize,
}

impl Lines {
    /// The item `step` goes to from `cursor`. Without a cursor every key starts at the first item,
    /// but End. From a line above a short last one, Down goes to the last item.
    pub(crate) fn target(self, cursor: Option<usize>, step: Step) -> usize {
        let last = self.len.saturating_sub(1);
        let Some(at) = cursor else {
            return if step == Step::Last { last } else { 0 };
        };
        let across = self.across.max(1);
        let page = self.page.max(1) * across;
        let to = match step {
            Step::Prev => at.saturating_sub(across),
            Step::Next => at + across,
            Step::Left => at.saturating_sub(1),
            Step::Right => at + 1,
            Step::PageUp => at.saturating_sub(page),
            Step::PageDown => at + page,
            Step::First => 0,
            Step::Last => last,
        };
        to.min(last)
    }
}

/// Binds the keys of [`on_steps`], and Ctrl+Space, where a list with this key context has the
/// keyboard.
pub(crate) fn bind_steps(context: &str, cx: &mut App) {
    let list = Some(context);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, list),
        KeyBinding::new("down", SelectNext, list),
        // Where items are beside each other. In the Details view of a folder these expand and
        // collapse a folder of the tree.
        KeyBinding::new("left", MoveLeft, list),
        KeyBinding::new("right", MoveRight, list),
        KeyBinding::new("pageup", SelectPageUp, list),
        KeyBinding::new("pagedown", SelectPageDown, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("shift-up", ExtendPrev, list),
        KeyBinding::new("shift-down", ExtendNext, list),
        KeyBinding::new("shift-left", ExtendLeft, list),
        KeyBinding::new("shift-right", ExtendRight, list),
        KeyBinding::new("shift-pageup", ExtendPageUp, list),
        KeyBinding::new("shift-pagedown", ExtendPageDown, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        // Ctrl+PageUp and Ctrl+PageDown stay the tab switch.
        KeyBinding::new("ctrl-up", CursorPrev, list),
        KeyBinding::new("ctrl-down", CursorNext, list),
        KeyBinding::new("ctrl-left", CursorLeft, list),
        KeyBinding::new("ctrl-right", CursorRight, list),
        KeyBinding::new("ctrl-home", CursorFirst, list),
        KeyBinding::new("ctrl-end", CursorLast, list),
        KeyBinding::new("ctrl-space", ToggleCursor, list),
        // Where Ctrl+Space turns the Chinese input method on and off (#944).
        KeyBinding::new("ctrl-alt-space", ToggleCursor, list),
    ]);
}

/// Has `go` called on the view for each key that goes through its list, with where it goes and
/// what it does with the selection.
pub(crate) fn on_steps<E, V, F>(el: E, cx: &Context<V>, go: F) -> E
where
    E: InteractiveElement,
    V: 'static,
    F: Fn(&mut V, Step, Landing, &mut Window, &mut Context<V>) + Copy + 'static,
{
    macro_rules! steps {
        ($el:expr, $($action:ty => $step:ident $landing:ident,)*) => {
            $el$(.on_action(cx.listener(move |this, _: &$action, window, cx| {
                go(this, Step::$step, Landing::$landing, window, cx);
            })))*
        };
    }
    steps!(el,
        SelectPrev => Prev Select,
        SelectNext => Next Select,
        MoveLeft => Left Select,
        MoveRight => Right Select,
        SelectPageUp => PageUp Select,
        SelectPageDown => PageDown Select,
        SelectFirst => First Select,
        SelectLast => Last Select,
        ExtendPrev => Prev Extend,
        ExtendNext => Next Extend,
        ExtendLeft => Left Extend,
        ExtendRight => Right Extend,
        ExtendPageUp => PageUp Extend,
        ExtendPageDown => PageDown Extend,
        ExtendFirst => First Extend,
        ExtendLast => Last Extend,
        CursorPrev => Prev Cursor,
        CursorNext => Next Cursor,
        CursorLeft => Left Cursor,
        CursorRight => Right Cursor,
        CursorFirst => First Cursor,
        CursorLast => Last Cursor,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_goes_by_lines_and_stays_in_the_list() {
        // Four to a line, the last line has two: 0..=3, 4..=7, 8..=9.
        let tiles = Lines {
            len: 10,
            across: 4,
            page: 2,
        };
        let go = |at: usize, step| tiles.target(Some(at), step);
        assert_eq!(go(1, Step::Next), 5);
        assert_eq!(go(7, Step::Next), 9, "the last line is short");
        assert_eq!(go(5, Step::Prev), 1);
        assert_eq!(go(2, Step::Prev), 0);
        assert_eq!(go(3, Step::Right), 4, "on to the next line");
        assert_eq!(go(9, Step::Right), 9);
        assert_eq!(go(0, Step::Left), 0);
        assert_eq!(go(1, Step::PageDown), 9);
        assert_eq!(go(9, Step::PageUp), 1);
        assert_eq!(go(5, Step::First), 0);
        assert_eq!(go(5, Step::Last), 9);

        // Nowhere yet: the first item, but End.
        assert_eq!(tiles.target(None, Step::Next), 0);
        assert_eq!(tiles.target(None, Step::PageDown), 0);
        assert_eq!(tiles.target(None, Step::Last), 9);

        // A list that isn't laid out yet still moves a row at a time.
        let rows = Lines {
            len: 3,
            across: 0,
            page: 0,
        };
        assert_eq!(rows.target(Some(0), Step::Next), 1);
        assert_eq!(rows.target(Some(0), Step::PageDown), 1);
        let none = Lines { len: 0, ..rows };
        assert_eq!(none.target(None, Step::Last), 0);
    }
}
