// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drag to reorder, as the sidebar's favorites do: the item taken leaves its place empty while a
//! copy of it follows the pointer, the others slide to their new places as the order changes
//! under the drag ([`crate::motion::Flip`]), and the order is the list's own from the first move.
//! Let go over the list, the item glides from under the pointer into its place. The favorites'
//! tiles and list, Home's cards, the tabs (in the sidebar and on top) and Settings > Context menu
//! all drag this way, rows down a list as well as tiles across a grid.
//!
//! The owner keeps a [`Reorder`] for the list and:
//! - calls [`Reorder::frame`] once a frame, before the items are built;
//! - draws each item through [`Reorder::item`], styled with [`draggable`];
//! - calls [`Reorder::lift`] as a drag starts (in `on_drag`) and [`Reorder::moving`] just before
//!   it changes the order under the drag;
//! - calls [`Reorder::settle`] when the item is let go over the list (in `on_drop`).
//!
//! A list that an item from another list can join (a favorite going from the list to the tiles)
//! [`Reorder::watch`]es the drag instead, and [`Reorder::set_lifted`] says when the item is
//! among its own.

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::Rc;

use gpui::{AnyElement, Pixels, Point, Styled};

use crate::motion::Flip;

/// One list's drag to reorder: which item is lifted, and the slides of the others.
pub struct Reorder<K> {
    flip: Rc<Flip<K>>,
    lifted: RefCell<Option<K>>,
    /// A drag this list follows is going on.
    active: Cell<bool>,
    /// Where the pointer took hold of the dragged item, from its top left corner.
    grab: Cell<Point<Pixels>>,
}

impl<K> Default for Reorder<K> {
    fn default() -> Self {
        Self {
            flip: Rc::new(Flip::default()),
            lifted: RefCell::new(None),
            active: Cell::new(false),
            grab: Cell::new(Point::default()),
        }
    }
}

impl<K: Eq + Hash + Clone + 'static> Reorder<K> {
    /// A drag of item `key`, taken hold of at `grab`, starts: its place stays empty, the items
    /// note where they are drawn.
    pub fn lift(&self, key: K, grab: Point<Pixels>) {
        self.watch(grab);
        *self.lifted.borrow_mut() = Some(key);
    }

    /// A drag that may bring an item into this list starts elsewhere (taken hold of at `grab`):
    /// the items note where they are drawn, so they slide when it comes in; none is lifted yet.
    pub fn watch(&self, grab: Point<Pixels>) {
        self.flip.start();
        self.active.set(true);
        self.grab.set(grab);
        *self.lifted.borrow_mut() = None;
    }

    /// The dragged item joined this list as `key` (its place left empty), or left it (`None`).
    pub fn set_lifted(&self, key: Option<K>) {
        if self.active.get() {
            *self.lifted.borrow_mut() = key;
        }
    }

    /// The drag ended: the lifted item is put back and the slides still running finish.
    pub fn end(&self) {
        if self.active.replace(false) {
            *self.lifted.borrow_mut() = None;
            self.flip.stop();
        }
    }

    /// Once a frame, before the items are built. `dragging`: a drag is still going on (once it
    /// isn't, the drag [`Self::end`]s).
    pub fn frame(&self, dragging: bool) {
        if !dragging {
            self.end();
        }
        self.flip.frame();
    }

    /// Whether item `key` is the one being dragged (`key` may be borrowed: a `&Path` for a
    /// `PathBuf`, so drawing an item asks without copying its key).
    pub fn is_lifted<Q>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
        Q: PartialEq + ?Sized,
    {
        self.lifted
            .borrow()
            .as_ref()
            .is_some_and(|lifted| <K as std::borrow::Borrow<Q>>::borrow(lifted) == key)
    }

    /// The order is about to change under the drag: the items that move slide from where they
    /// are drawn now.
    pub fn moving(&self) {
        self.flip.moved();
    }

    /// Item `key` was let go over the list with the pointer at `mouse`, its copy drawn `scale`
    /// times its size (lifted a little, or 1): it glides from there into its place.
    pub fn settle(&self, key: K, mouse: Point<Pixels>, scale: f32) {
        self.flip.settle(key, mouse, self.grab.get(), scale);
    }

    /// Whether items are drawn through [`Self::item`] now (during a drag and while they slide):
    /// for an owner that wraps more than the items themselves.
    pub fn wanted(&self) -> bool {
        self.flip.wanted()
    }

    /// `item`, known as `key`, drawn where it slides to.
    pub fn item(&self, key: K, item: AnyElement) -> AnyElement {
        self.flip.row(key, item)
    }

    /// Tests: where item `key` is sliding from (its offset from its place), while it slides.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sliding_from(&self, key: &K) -> Option<(f32, f32)> {
        self.flip.sliding_from(key)
    }

    /// Tests: the items sliding now.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sliding(&self) -> Vec<K> {
        self.flip.sliding()
    }
}

/// Where a dragged item lands, in every list that shows it with a mark rather than with the others
/// making room (the favorites, Settings > Context menu's order): a short accent bar, rounded at
/// both ends, beside an item that sits in a row of them (`vertical`) or a line over a row, laid in
/// the item's `relative` wrapper at its start (`before`) or end. It takes no room, and it is never
/// a bar along an item's edge, which is what marks a changed setting (#2013).
pub fn insertion_mark(vertical: bool, before: bool) -> gpui::Div {
    use gpui::{div, px};
    let bar = div()
        .absolute()
        .rounded(crate::theme::R_FULL)
        .bg(crate::theme::signal());
    if vertical {
        let bar = bar
            .top(crate::theme::s_4())
            .bottom(crate::theme::s_4())
            .w(px(2.));
        if before {
            bar.left(px(-3.))
        } else {
            bar.right(px(-3.))
        }
    } else {
        let bar = bar
            .left(crate::theme::s_4())
            .right(crate::theme::s_4())
            .h(px(2.));
        if before {
            bar.top(px(-2.))
        } else {
            bar.bottom(px(-2.))
        }
    }
}

/// What follows the pointer while an item of a list that shows where it lands with
/// [`insertion_mark`] is dragged (Settings > Context menu's rows, the details columns in Settings):
/// `item`, below and to the right of the pointer, so that the mark is in view; that is half the
/// item's `height` from the pointer at most. `grabbed`: where in the item the pointer took hold of
/// it, which GPUI draws the drag's view that far up and left of the pointer.
pub fn follow_pointer(
    grabbed: Point<Pixels>,
    height: Pixels,
    item: impl gpui::IntoElement,
) -> gpui::Div {
    use gpui::{ParentElement as _, div};
    div()
        .pl(grabbed.x + crate::theme::s_12())
        .pt(grabbed.y + height / 2. + crate::theme::s_4())
        .child(item)
}

/// Styles an item that drags to reorder: the hand at rest, as on the favorites tiles, and its
/// place left empty while it is `lifted` (the copy under the pointer stands in for it).
///
/// The hand, not a grab cursor: Windows has none of its own, and GPUI draws its open and closed
/// hands as the plain arrow there.
pub fn draggable<E: Styled>(el: E, lifted: bool) -> E {
    let el = el.cursor_pointer();
    if lifted { el.invisible() } else { el }
}
