// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where the window draws what the layout editor arranges (`workspace/edit_layout.rs`): while
//! the editor is open, the real controls (the pane bar's buttons, the navigation group, the
//! sidebar's headings, the tab strip) and the places they can go note their bounds as they are
//! laid out, and the editor draws its outlines and handles over them on the next frame. Nothing
//! is drawn twice: the editor only reads where the window's own controls are.
//!
//! While the editor is closed [`mark`] adds nothing to the element; the one check it makes is a
//! look at a thread-local `Option`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{AnyWindowHandle, App, Bounds, ParentElement, Pixels, Styled, Window, canvas};

use super::Item;

/// Something the editor needs to know the place of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Mark {
    /// An arrangeable item where the window draws it: a pane bar button (with its wrapper), Back,
    /// Forward, Refresh and the pen, a sidebar section's heading (Home's and the Shelf's rows,
    /// the tabs' heading).
    Item(Item),
    /// A drive or folder under This PC or Network, by its [`place_key`].
    Place(u64),
    /// The sidebar's top row: a place of the navigation group.
    SidebarTop,
    /// The sidebar's places, under the headings too: the sidebar region reaches past its last
    /// heading to the rows under it.
    SidebarPlaces,
    /// The sidebar's bottom row: a place of the Shelf and the Recycle Bin.
    SidebarFoot,
    /// The active pane's bar: a place of the navigation group.
    PaneBar,
    /// The other pane's bar, in a split tab: the editor draws the same bar there, following.
    OtherPaneBar,
    /// A button on the editor's own bar: where its label shows while the pointer is on it.
    Tile(Item),
    /// The editor's dock, under the window's content.
    Dock,
}

/// What the place at `path` goes by in the editor, wherever it moves.
pub(crate) fn place_key(path: &std::path::Path) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

/// The bounds noted in one window.
pub(crate) struct Marks {
    window: AnyWindowHandle,
    /// Noted as the frame being drawn is laid out.
    drawn: RefCell<HashMap<Mark, Bounds<Pixels>>>,
    /// What the editor drew from (the last frame's).
    seen: RefCell<HashMap<Mark, Bounds<Pixels>>>,
    /// Another frame was asked for: something is drawn elsewhere than the editor last saw.
    asked: Cell<bool>,
}

impl Marks {
    /// A frame starts: what the last one noted is what the editor draws from now ([`Self::seen`]),
    /// and the frame being drawn notes its own.
    pub(crate) fn begin(&self) {
        let last = std::mem::take(&mut *self.drawn.borrow_mut());
        *self.seen.borrow_mut() = last;
        self.asked.set(false);
    }

    /// Where everything was drawn in the last frame.
    pub(crate) fn seen(&self) -> HashMap<Mark, Bounds<Pixels>> {
        self.seen.borrow().clone()
    }

    /// `mark` is drawn at `bounds`: when the editor drew from somewhere else, the window draws
    /// again once this frame is done.
    fn note(&self, mark: Mark, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
        if window.window_handle() != self.window {
            return;
        }
        self.drawn.borrow_mut().insert(mark, bounds);
        let moved = self.seen.borrow().get(&mark) != Some(&bounds);
        if moved && !self.asked.replace(true) {
            window.defer(cx, |window, _| window.refresh());
        }
    }
}

thread_local! {
    /// The open layout editor's marks (one editor at a time; [`Marks`] says which window).
    static MARKS: RefCell<Option<Rc<Marks>>> = const { RefCell::new(None) };
    /// How tall the editor's own pane bar was drawn last ([`bar_room`]).
    static BAR_ROOM: Cell<Pixels> = const { Cell::new(Pixels::ZERO) };
}

/// How tall the layout editor's own pane bar was drawn last: in a narrow pane its buttons take
/// two rows, and the pane's bar under it makes that room, so it covers none of the list. Zero
/// while no editor is open.
pub(crate) fn bar_room() -> Pixels {
    if on() { BAR_ROOM.get() } else { Pixels::ZERO }
}

/// The editor's own pane bar was drawn `height` tall: the window draws again when that changed.
pub(crate) fn note_bar_room(height: Pixels, window: &mut Window) {
    if BAR_ROOM.replace(height) != height {
        crate::redraw::after_this_frame(window);
    }
}

/// The layout editor opens in `window`: from now on the marked controls note where they are.
pub(crate) fn start(window: AnyWindowHandle) -> Rc<Marks> {
    let marks = Rc::new(Marks {
        window,
        drawn: RefCell::default(),
        seen: RefCell::default(),
        asked: Cell::new(false),
    });
    MARKS.with_borrow_mut(|m| *m = Some(Rc::clone(&marks)));
    marks
}

/// The layout editor that noted into `marks` closed: nothing notes its place any more (unless
/// another window's editor opened since).
pub(crate) fn stop(marks: &Rc<Marks>) {
    MARKS.with_borrow_mut(|m| {
        if m.as_ref().is_some_and(|open| Rc::ptr_eq(open, marks)) {
            *m = None;
            BAR_ROOM.set(Pixels::ZERO);
        }
    });
}

/// Whether a layout editor is open (the window draws the room it keeps for the tab strip).
pub(crate) fn on() -> bool {
    MARKS.with_borrow(Option::is_some)
}

/// Whether `window` has the open layout editor.
pub(crate) fn on_in(window: &Window) -> bool {
    MARKS.with_borrow(|m| {
        m.as_ref()
            .is_some_and(|marks| marks.window == window.window_handle())
    })
}

/// `el`, which notes where it is drawn as `mark` while a layout editor is open; as it is
/// otherwise.
pub(crate) fn mark<E: ParentElement + Styled>(el: E, mark: Mark) -> E {
    let Some(marks) = MARKS.with_borrow(Clone::clone) else {
        return el;
    };
    el.relative().child(
        canvas(
            move |bounds, window, cx| marks.note(mark, bounds, window, cx),
            |_, (), _, _| {},
        )
        // From the element's corner, not its content's: a padded element (the dock) notes
        // its whole box.
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}
