// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Input method text in the file list: type-ahead in Chinese, Japanese or Korean, as in File
//! Explorer. While the list has the keyboard it takes text input, so an input method composes
//! there; what it composes shows in a small box under the cursor item and selects nothing, and
//! the text it commits goes to the type-ahead as typed letters do (`Explorer::type_ahead`).
//!
//! Keys the list binds keep working: an input method passes them through while nothing is being
//! composed. A letter typed without one is taken by `on_list_key_down`, which stops the key, so
//! Windows never turns it into a character for this handler too; only a key the list leaves
//! (a letter typed with AltGr) reaches the type-ahead from here.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, Context, ElementInputHandler, EntityInputHandler, Pixels, Point,
    SharedString, UTF16Selection, Window, canvas, div, point, prelude::*, size,
};

use super::Explorer;
use crate::theme;

/// The composition under way in the list, and where the list and its cursor item were drawn.
#[derive(Default)]
pub(super) struct ListIme {
    /// What the input method is composing (its marked text); empty while nothing is.
    marked: String,
    /// The cursor item's bounds on the last frame (window coordinates), drawn while the list had
    /// the keyboard.
    anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The list's bounds on the last frame (window coordinates).
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// A space that came as a character is being sent on as the Space key: with no binding for
    /// that key, its character comes back here, and is dropped rather than sent on again.
    forwarding_space: Rc<Cell<bool>>,
}

impl ListIme {
    /// Gives up the composition (the list lost the keyboard). True if there was one.
    pub(super) fn clear(&mut self) -> bool {
        let had = !self.marked.is_empty();
        self.marked.clear();
        had
    }
}

/// The composition box's height: a small control's, one line of list text.
fn box_height() -> Pixels {
    theme::h_ctl_sm()
}

/// Where the composition box goes (window coordinates): under the cursor item `anchor`, or over
/// it when there is no room below, inside the list `area`; without a cursor item on screen, at
/// the list's top left.
fn box_origin(anchor: Option<Bounds<Pixels>>, area: Bounds<Pixels>) -> Point<Pixels> {
    let height = box_height();
    match anchor.filter(|a| a.intersects(&area)) {
        Some(a) => {
            let y = if a.bottom() + height <= area.bottom() {
                a.bottom()
            } else {
                (a.top() - height).max(area.top())
            };
            point(a.left().max(area.left()), y)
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

impl Explorer {
    /// Whether the list takes an input method's text now: where typed letters do type-ahead.
    /// Not while searching or filtering (the keys go to the search box) nor under a dialog over
    /// the list; there the input method stays off in the list, as before.
    fn takes_composed_text(&self) -> bool {
        self.model.is_some()
            && !self.search.mode
            && !self.is_filtering()
            && !self.confirm_dialog.is_open()
    }

    /// A probe in the cursor item that notes where it is drawn, for the composition box and the
    /// input method's candidate window. Only drawn while the list has the keyboard.
    pub(super) fn ime_anchor_probe(&self) -> AnyElement {
        let anchor = Rc::clone(&self.list_ime.anchor);
        canvas(
            move |bounds, _, _| anchor.set(Some(bounds)),
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Over the list while it has the keyboard: its text input for input methods, and the box
    /// with what one is composing.
    pub(super) fn render_list_ime(&self, focused: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // Where the cursor item was on the last frame; this frame's rows note it again (a cursor
        // item scrolled out of the list notes nothing).
        let anchor = self.list_ime.anchor.take();
        if !focused {
            return Vec::new();
        }
        let view = cx.entity();
        let focus = self.list_focus.clone();
        let area = Rc::clone(&self.list_ime.area);
        let input = canvas(
            move |bounds, _, _| area.set(Some(bounds)),
            move |bounds, (), window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element();
        let mut out = vec![input];
        if let Some(area) = self.list_ime.area.get()
            && !self.list_ime.marked.is_empty()
        {
            let at = box_origin(anchor, area) - area.origin;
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
                    .child(SharedString::from(self.list_ime.marked.clone()))
                    .into_any_element(),
            );
        }
        out
    }
}

impl EntityInputHandler for Explorer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let marked = &self.list_ime.marked;
        let start = byte_offset(marked, range.start);
        let end = byte_offset(marked, range.end).max(start);
        adjusted_range.replace(utf16_len(&marked[..start])..utf16_len(&marked[..end]));
        Some(marked[start..end].to_owned())
    }

    /// The caret is at the end of the composition (the list has no text of its own).
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = utf16_len(&self.list_ime.marked);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        (!self.list_ime.marked.is_empty()).then(|| 0..utf16_len(&self.list_ime.marked))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.list_ime.clear() {
            cx.notify();
        }
    }

    /// Committed text (or a character Windows made of a key the list left): the type-ahead,
    /// as for typed letters.
    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.list_ime.clear() {
            cx.notify();
        }
        // As for a key: none between the clicks and the rename (#89).
        self.press.rename_wait = None;
        if text.is_empty() || text.chars().any(char::is_control) || !self.takes_composed_text() {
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
        if space && !self.typeahead.is_typing(std::time::Instant::now()) {
            if self.list_ime.forwarding_space.get() {
                return;
            }
            // A held Space is one press, as a key event of it would be (#1801).
            if repeated {
                return;
            }
            let forwarding = Rc::clone(&self.list_ime.forwarding_space);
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
    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The keys composing it are a key press each: none between the clicks and the rename.
        self.press.rename_wait = None;
        if !self.takes_composed_text() {
            return;
        }
        new_text.clone_into(&mut self.list_ime.marked);
        cx.notify();
    }

    /// Where the input method puts its candidate window: at the start of the composition box.
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let area = self.list_ime.area.get().unwrap_or(element_bounds);
        let origin = box_origin(self.list_ime.anchor.get(), area);
        Some(Bounds::new(
            point(origin.x + theme::s_8(), origin.y),
            size(Pixels::ZERO, box_height()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    /// Off where the list takes no type-ahead: the input method is off there too.
    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.takes_composed_text()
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
