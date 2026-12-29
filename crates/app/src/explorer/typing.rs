// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Typing in a list of items: it goes to the item whose name starts so, as in File Explorer, in a
//! folder and in the Recycle Bin alike ([`TypedList`]).
//!
//! In Chinese, Japanese or Korean too: while the list has the keyboard it takes text input, so an
//! input method composes there; what it composes shows in a small box under the cursor item and
//! selects nothing, and the text it commits is typed as letters are.
//!
//! Keys the list binds keep working: an input method passes them through while nothing is being
//! composed. A letter typed without one is taken by the list's key handler
//! ([`TypedList::key_typed`]), which stops the key, so Windows never turns it into a character for
//! this handler too; only a key the list leaves (a letter typed with AltGr) is typed from here.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use arke_core::{Entry, TypeAhead};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, InputHandler, KeyDownEvent, Pixels,
    Point, SharedString, UTF16Selection, Window, canvas, div, point, prelude::*, size,
};

use super::Explorer;
use crate::theme;

/// The name being typed in a list, the composition under way there, and where the list and its
/// cursor item were drawn.
#[derive(Default)]
pub(crate) struct ListTyping {
    /// The letters typed so far.
    ahead: TypeAhead,
    /// What the input method is composing (its marked text); empty while nothing is.
    marked: String,
    /// The cursor item's bounds on the last frame (window coordinates), if it was drawn.
    cursor: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The list's bounds on the last frame (window coordinates).
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// A space that came as a character is being sent on as the Space key: with no binding for
    /// that key, its character comes back here, and is dropped rather than sent on again.
    forwarding_space: Rc<Cell<bool>>,
}

impl ListTyping {
    /// A name is being typed (the last letter was a moment ago): a space is part of it.
    pub(crate) fn under_way(&self) -> bool {
        self.ahead.is_typing(Instant::now())
    }

    /// Forgets the letters typed (the list shows something else).
    pub(crate) fn reset(&mut self) {
        self.ahead.reset();
    }

    /// Gives up the composition (the list lost the keyboard). True if there was one.
    pub(crate) fn give_up(&mut self) -> bool {
        let had = !self.marked.is_empty();
        self.marked.clear();
        had
    }

    /// Where the cursor item is, if it is in view.
    pub(crate) fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        self.cursor.get()
    }

    /// A probe in the cursor item that notes where it is drawn, for the composition box and the
    /// input method's candidate window.
    pub(crate) fn cursor_probe(&self) -> AnyElement {
        let cursor = Rc::clone(&self.cursor);
        canvas(
            move |bounds, _, _| cursor.set(Some(bounds)),
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }
}

/// The text a key press types: none with Ctrl, Alt or the Windows key held, nor for a key that
/// isn't a character.
pub(crate) fn typed_text(event: &KeyDownEvent) -> Option<&str> {
    let held = event.keystroke.modifiers;
    if held.control || held.alt || held.platform {
        return None;
    }
    let text = event.keystroke.key_char.as_deref()?;
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

/// A list of items in which typing goes to one.
pub(crate) trait TypedList: Sized + 'static {
    fn typing(&self) -> &ListTyping;
    fn typing_mut(&mut self) -> &mut ListTyping;

    /// What has the keyboard while the list does.
    fn keyboard(&self) -> &FocusHandle;

    /// Whether typing goes to an item now. The input method is off where it doesn't.
    fn takes_typing(&self) -> bool;

    /// The items in the order they show, and which one the cursor is on.
    fn typed_among(&mut self) -> Option<(Arc<Vec<Entry>>, Option<usize>)>;

    /// The item at `ix` was typed to: it is selected and scrolled to.
    fn go_to_typed(&mut self, ix: usize, cx: &mut Context<Self>);

    /// Space, where it is no part of a name and no command's key: selects the item the keyboard
    /// is on, or the first one, as in File Explorer (#2327).
    fn select_with_space(&mut self, cx: &mut Context<Self>);

    /// The system's default sound: nothing has the name typed.
    fn beep(&self);

    /// The list lost the keyboard (a click elsewhere): a composition in it ends.
    fn keyboard_left(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.typing_mut().give_up() {
            cx.notify();
        }
    }

    /// A key was pressed that an input method took.
    fn key_pressed(&mut self) {}

    /// A key press that types `text` ([`typed_text`]) and is nothing else to the list.
    fn key_typed(&mut self, text: &str, held: bool, cx: &mut Context<Self>) {
        if text == " " && !self.typing().under_way() {
            if !held {
                self.select_with_space(cx);
            }
            cx.stop_propagation();
            return;
        }
        // Taken here, the key is stopped, so Windows doesn't also make it a character for the
        // list's input method handler ([`TypedInput`]): a letter counts once.
        if self.type_ahead(text, held, cx) {
            cx.stop_propagation();
        }
    }

    /// Goes to the item whose name starts with what was typed, `text` the latest of it, by a key
    /// or an input method. When there is none, the system's default sound says so, as in File
    /// Explorer (#1693), unless `quiet` (the repeats of a held key). False when typing goes to no
    /// item now, or it is a space outside a name being typed.
    fn type_ahead(&mut self, text: &str, quiet: bool, cx: &mut Context<Self>) -> bool {
        // Space starts no name: it is the Quick Look command's key, or selects.
        if text == " " && !self.typing().under_way() || !self.takes_typing() {
            return false;
        }
        let Some((list, cursor)) = self.typed_among() else {
            return false;
        };
        let ahead = &mut self.typing_mut().ahead;
        if let Some(ix) = ahead.input(text, Instant::now(), &list, cursor) {
            self.go_to_typed(ix, cx);
        } else if !quiet {
            self.beep();
        }
        true
    }

    /// Over the list while it has the keyboard (`focused`): its text input for input methods, and
    /// the box with what one is composing.
    fn render_typing(&self, focused: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // Where the cursor item was on the last frame; this frame's rows note it again (a cursor
        // item scrolled out of the list notes nothing).
        let typing = self.typing();
        let cursor = typing.cursor.take();
        if !focused {
            return Vec::new();
        }
        let list = cx.entity();
        let focus = self.keyboard().clone();
        let area = Rc::clone(&typing.area);
        let input = canvas(
            move |bounds, _, _| area.set(Some(bounds)),
            move |bounds, (), window, cx| {
                window.handle_input(&focus, TypedInput { list, bounds }, cx);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element();
        let mut out = vec![input];
        if let Some(area) = typing.area.get()
            && !typing.marked.is_empty()
        {
            let at = box_origin(cursor, area) - area.origin;
            out.push(
                div()
                    .debug_selector(|| "list-ime-composition".to_owned())
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .h(box_height())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .rounded(theme::r_4())
                    .bg(theme::overlay())
                    .border_1()
                    .border_color(theme::line())
                    .shadow(theme::elev_tooltip())
                    .text_color(theme::text())
                    .whitespace_nowrap()
                    // Underlined as text being composed is in a text box.
                    .underline()
                    .child(SharedString::from(typing.marked.clone()))
                    .into_any_element(),
            );
        }
        out
    }

    /// Text an input method committed, or a character Windows made of a key the list left: typed
    /// as letters are.
    fn commit(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.typing_mut().give_up() {
            cx.notify();
        }
        self.key_pressed();
        if text.is_empty() || text.chars().any(char::is_control) || !self.takes_typing() {
            return;
        }
        // A space that comes as a character rather than a key: remote desktop tools send what is
        // typed as characters (VK_PACKET), so the Space key's binding (Quick Look) never saw it.
        // Outside a name being typed it is the key, bound as the user set it.
        // A key an input method took (a Chinese one takes Space) gives no key event, only this
        // text, after the key message: whether that message was the keyboard repeating a held key
        // is what the window knows (`last_key_down_repeated`).
        let repeated = window.last_key_down_repeated();
        // Full-width typing makes the wide space of it, which is the same key (#2790).
        let space = matches!(text, " " | "\u{3000}");
        if space && !self.typing().under_way() {
            // A held Space is one press, as a key event of it would be (#1801).
            if repeated || self.typing().forwarding_space.get() {
                return;
            }
            let forwarding = Rc::clone(&self.typing().forwarding_space);
            // After this handler: the key's actions update this view again.
            window.defer(cx, move |window, cx| {
                forwarding.set(true);
                window.dispatch_keystroke(
                    gpui::Keystroke {
                        modifiers: gpui::Modifiers::default(),
                        key: "space".into(),
                        key_char: None,
                    },
                    cx,
                );
                forwarding.set(false);
            });
            return;
        }
        // Alt let go after keys of the number pad makes a character of its own, which nobody may
        // have meant to type (Alt+Left sent as the pad's 4): no sound says that nothing is named
        // so (#2719).
        let quiet = repeated || window.text_is_alt_code();
        self.type_ahead(text, quiet, cx);
    }

    /// Text being composed: shown, and nothing is selected until it is committed.
    fn compose(&mut self, text: &str, cx: &mut Context<Self>) {
        self.key_pressed();
        if self.takes_typing() {
            text.clone_into(&mut self.typing_mut().marked);
            cx.notify();
        }
    }
}

/// The composition box's height: a small control's, one line of list text.
fn box_height() -> Pixels {
    theme::h_ctl_sm()
}

/// Where the composition box goes (window coordinates): under the cursor item, or over it when
/// there is no room below, inside the list `area`; without a cursor item on screen, at the list's
/// top left.
fn box_origin(cursor: Option<Bounds<Pixels>>, area: Bounds<Pixels>) -> Point<Pixels> {
    let height = box_height();
    match cursor.filter(|c| c.intersects(&area)) {
        Some(c) => {
            let y = if c.bottom() + height <= area.bottom() {
                c.bottom()
            } else {
                (c.top() - height).max(area.top())
            };
            point(c.left().max(area.left()), y)
        }
        None => point(area.left() + theme::s_8(), area.top() + theme::s_8()),
    }
}

/// The byte offset in `text` of UTF-16 offset `utf16`, clamped to the text.
fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut count = 0;
    for (byte, c) in text.char_indices() {
        if count >= utf16 {
            return byte;
        }
        count += c.len_utf16();
    }
    text.len()
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The list as what an input method writes into. It has no text of its own but what is being
/// composed.
struct TypedInput<V> {
    list: Entity<V>,
    /// The list, in the window.
    bounds: Bounds<Pixels>,
}

impl<V> TypedInput<V>
where
    V: TypedList,
{
    fn marked<'a>(&self, cx: &'a App) -> &'a str {
        &self.list.read(cx).typing().marked
    }
}

impl<V: TypedList> InputHandler for TypedInput<V> {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let marked = self.marked(cx);
        let start = byte_offset(marked, range.start);
        let end = byte_offset(marked, range.end).max(start);
        adjusted_range.replace(utf16_len(&marked[..start])..utf16_len(&marked[..end]));
        Some(marked[start..end].to_owned())
    }

    /// The caret is at the end of the composition.
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        let end = utf16_len(self.marked(cx));
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&mut self, _window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let marked = self.marked(cx);
        (!marked.is_empty()).then(|| 0..utf16_len(marked))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut App) {
        self.list.update(cx, |list, cx| {
            if list.typing_mut().give_up() {
                cx.notify();
            }
        });
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.list
            .update(cx, |list, cx| list.commit(text, window, cx));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.list.update(cx, |list, cx| list.compose(new_text, cx));
    }

    /// Where the input method puts its candidate window: at the start of the composition box.
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let typing = self.list.read(cx).typing();
        let area = typing.area.get().unwrap_or(self.bounds);
        let origin = box_origin(typing.cursor.get(), area);
        Some(Bounds::new(
            point(origin.x + theme::s_8(), origin.y),
            size(Pixels::ZERO, box_height()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }

    fn accepts_text_input(&mut self, _window: &mut Window, cx: &mut App) -> bool {
        self.list.read(cx).takes_typing()
    }
}

impl TypedList for Explorer {
    fn typing(&self) -> &ListTyping {
        &self.typing
    }

    fn typing_mut(&mut self) -> &mut ListTyping {
        &mut self.typing
    }

    fn keyboard(&self) -> &FocusHandle {
        &self.list_focus
    }

    /// Not while searching or filtering (the keys go to the search box) nor under a dialog over
    /// the list.
    fn takes_typing(&self) -> bool {
        self.model.is_some()
            && !self.search.mode
            && !self.is_filtering()
            && !self.confirm_dialog.is_open()
    }

    /// The list on screen, so a match inside an expanded folder lands on its own row.
    fn typed_among(&mut self) -> Option<(Arc<Vec<Entry>>, Option<usize>)> {
        self.view().map(|view| (view, self.cursor))
    }

    fn go_to_typed(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.select_index(ix, cx);
    }

    fn select_with_space(&mut self, cx: &mut Context<Self>) {
        if !self.stick_selected(cx) {
            self.select_index(self.current_cursor().unwrap_or(0), cx);
        }
    }

    fn beep(&self) {
        self.services.shell.beep();
    }

    /// None between the clicks and the rename (#89).
    fn key_pressed(&mut self) {
        self.press.rename_wait = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn the_box_goes_under_the_cursor_item_or_over_it_at_the_bottom() {
        let area = bounds(0., 100., 400., 300.);
        let row = bounds(10., 150., 300., 32.);
        assert_eq!(box_origin(Some(row), area), point(px(10.), px(182.)));
        // The last row on screen: no room below, so over it.
        let last = bounds(10., 380., 300., 20.);
        assert_eq!(
            box_origin(Some(last), area),
            point(px(10.), px(380.) - box_height())
        );
        // The cursor item scrolled out of the list: the list's corner.
        let gone = bounds(10., 900., 300., 32.);
        assert_eq!(
            box_origin(Some(gone), area),
            point(theme::s_8(), px(100.) + theme::s_8())
        );
        assert_eq!(box_origin(None, area), box_origin(Some(gone), area));
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        let text = "a\u{6587}\u{1F600}b";
        assert_eq!(byte_offset(text, 0), 0);
        assert_eq!(byte_offset(text, 1), 1);
        assert_eq!(byte_offset(text, 2), 4);
        // Past the surrogate pair.
        assert_eq!(byte_offset(text, 4), 8);
        assert_eq!(byte_offset(text, 9), text.len());
        assert_eq!(utf16_len(text), 5);
    }
}
