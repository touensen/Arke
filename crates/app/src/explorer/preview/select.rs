// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Selecting a preview's text with the mouse and copying it (#273): plain text and code,
//! Markdown, and the text of Office documents and slides, in the side pane and in Quick Look.
//! Nothing can be edited.
//!
//! A surface's text is drawn as pieces in reading order: a line of a text file, or a heading,
//! paragraph, list item, table cell or code block of a document. Each piece's text element
//! registers its layout once it is placed ([`TextSelect::probe`]), so a press or a drag finds the
//! piece under the pointer (or the nearest one) and the byte in it. Only what was drawn is looked
//! at, so a long file costs no more than the lines on screen. A selection runs from the spot
//! pressed to the spot the pointer is at, across pieces, and each piece draws its part with the
//! selection color behind it.
//!
//! The keyboard stays with the list, so Space, the arrows and Esc work as before: Ctrl+C copies
//! the selected text while there is some (`Explorer::copy_files`), and a press anywhere else in
//! the pane drops the selection, so Ctrl+C copies files again. While Quick Look is open the
//! Select all key takes its text (`Explorer::select_all`); with the pane it selects files.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, Context, DispatchPhase, HighlightStyle, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollHandle, SharedString, StyledText,
    TextLayout, TextRun, canvas, div, point, prelude::*, px,
};

use super::super::spawn_thread;
use super::PreviewBody;
use super::pane::{PreviewEvent, PreviewPane};
use crate::theme;

/// A place in a surface's text: a piece, and a byte offset in its text (past its end means its
/// end).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Spot {
    pub(crate) piece: usize,
    pub(crate) offset: usize,
}

/// The piece a selection of everything ends in: the last one, however many there turn out to be
/// (a long file is read only as far as it was scrolled to).
pub(crate) const LAST_PIECE: usize = usize::MAX;

/// A piece of text placed in the last frame, or a row of one too long to place whole.
struct Drawn {
    /// The piece's whole text
    whole: SharedString,
    /// What `layout` lays out: `whole`, or the row of it
    text: SharedString,
    layout: TextLayout,
}

#[derive(Default)]
struct State {
    /// The pieces placed in the last frame, by number and the offset they were drawn from.
    drawn: BTreeMap<(usize, usize), Drawn>,
    /// Documents: every piece's text, in order, for copying (a text file's lines are its own).
    texts: Vec<SharedString>,
    /// Where the selection started; `None` without one.
    anchor: Option<Spot>,
    /// Where it ends: the spot the pointer is at while dragging.
    head: Spot,
    /// The left button went down on the text and is still down.
    held: bool,
    /// Where the last press on the text was, until the pane's own press handler sees it.
    pressed_at: Option<Point<Pixels>>,
}

/// The text selected on one surface (the side pane or Quick Look), shared with the elements that
/// draw its pieces.
#[derive(Clone, Default)]
pub(crate) struct TextSelect(Rc<RefCell<State>>);

impl TextSelect {
    /// A new frame of the surface is built: its pieces are placed again.
    pub(crate) fn begin_frame(&self) {
        let mut state = self.0.borrow_mut();
        state.drawn.clear();
        state.texts.clear();
    }

    /// A document's next piece, `text`: its number, the text kept for copying.
    pub(crate) fn piece(&self, text: &SharedString) -> usize {
        let mut state = self.0.borrow_mut();
        state.texts.push(text.clone());
        state.texts.len() - 1
    }

    /// The pieces of the document drawn last.
    pub(crate) fn pieces(&self) -> usize {
        self.0.borrow().texts.len()
    }

    /// The selection, in text order, unless it is empty.
    pub(crate) fn selected(&self) -> Option<(Spot, Spot)> {
        let (anchor, head) = {
            let state = self.0.borrow();
            (state.anchor?, state.head)
        };
        (anchor != head).then(|| (anchor.min(head), anchor.max(head)))
    }

    /// The bytes of piece `piece`, whose text is `text`, that are selected.
    pub(crate) fn range_in(&self, piece: usize, text: &str) -> Option<Range<usize>> {
        let (from, to) = self.selected()?;
        if piece < from.piece || piece > to.piece {
            return None;
        }
        let start = if piece == from.piece {
            text.floor_char_boundary(from.offset.min(text.len()))
        } else {
            0
        };
        let end = if piece == to.piece {
            text.floor_char_boundary(to.offset.min(text.len()))
        } else {
            text.len()
        };
        (start < end).then_some(start..end)
    }

    /// An empty box over piece `piece`'s text element that, once the element is placed, records
    /// where it is, so a press can be mapped to the piece. Goes right after the element, in a
    /// parent that is `relative`.
    pub(crate) fn probe(
        &self,
        piece: usize,
        text: SharedString,
        layout: TextLayout,
    ) -> impl IntoElement + use<> {
        self.probe_row(piece, text.clone(), 0, text, layout)
    }

    /// [`Self::probe`] for a row of a long piece: `row`, from byte `start` of its text `whole`.
    pub(crate) fn probe_row(
        &self,
        piece: usize,
        whole: SharedString,
        start: usize,
        row: SharedString,
        layout: TextLayout,
    ) -> impl IntoElement + use<> {
        let select = self.clone();
        // The text element before it in the same parent is placed first, so its layout knows
        // where it is by now.
        canvas(
            move |_, _, _| {
                let drawn = Drawn {
                    whole,
                    text: row,
                    layout,
                };
                select.0.borrow_mut().drawn.insert((piece, start), drawn);
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The spot at `at`, in the drawn piece there or the nearest one; and that piece's text.
    fn spot_at(&self, at: Point<Pixels>) -> Option<(Spot, SharedString)> {
        let state = self.0.borrow();
        let (&(piece, start), drawn) = state
            .drawn
            .iter()
            .min_by_key(|(_, drawn)| distance(drawn.layout.bounds(), at))?;
        let offset = start + index_at(&drawn.layout, &drawn.text, at);
        Some((Spot { piece, offset }, drawn.whole.clone()))
    }

    /// The left button went down at `at` on the text, the `clicks`th time in a row: a click starts
    /// a selection there (Shift extends the one there is), a double click takes the word, a
    /// triple click the whole piece. Whether anything changed.
    pub(crate) fn press(&self, at: Point<Pixels>, clicks: usize, shift: bool) -> bool {
        let Some((spot, text)) = self.spot_at(at) else {
            return false;
        };
        let mut state = self.0.borrow_mut();
        let piece = spot.piece;
        match clicks {
            2 if !shift => {
                let word = crate::text_input::word_at(&text, spot.offset.min(text.len()));
                state.anchor = Some(Spot {
                    piece,
                    offset: word.start,
                });
                state.head = Spot {
                    piece,
                    offset: word.end,
                };
                state.held = false;
            }
            3.. if !shift => {
                state.anchor = Some(Spot { piece, offset: 0 });
                state.head = Spot {
                    piece,
                    offset: text.len(),
                };
                state.held = false;
            }
            _ if shift && state.anchor.is_some() => {
                state.head = spot;
                state.held = true;
            }
            _ => {
                state.anchor = Some(spot);
                state.head = spot;
                state.held = true;
            }
        }
        drop(state);
        true
    }

    /// The pointer moved to `at` with the button down: the selection follows it. Whether it
    /// changed.
    pub(crate) fn drag(&self, at: Point<Pixels>) -> bool {
        if !self.held() {
            return false;
        }
        let Some((spot, _)) = self.spot_at(at) else {
            return false;
        };
        std::mem::replace(&mut self.0.borrow_mut().head, spot) != spot
    }

    /// The button went up.
    pub(crate) fn release(&self) {
        self.0.borrow_mut().held = false;
    }

    /// A drag of the selection is under way.
    pub(crate) fn held(&self) -> bool {
        self.0.borrow().held
    }

    /// Drops the selection; whether there was one.
    pub(crate) fn clear(&self) -> bool {
        let mut state = self.0.borrow_mut();
        state.held = false;
        state.head = Spot::default();
        state.anchor.take().is_some()
    }

    /// Selects everything up to the end of piece `last`.
    pub(crate) fn select_all(&self, last: usize) {
        let mut state = self.0.borrow_mut();
        state.anchor = Some(Spot::default());
        state.head = Spot {
            piece: last,
            offset: usize::MAX,
        };
        state.held = false;
    }

    /// A press on the text at `at`, for the pane to recognize when it sees the same press.
    pub(crate) fn note_press(&self, at: Point<Pixels>) {
        self.0.borrow_mut().pressed_at = Some(at);
    }

    /// Whether the press at `at` was one on the text ([`Self::note_press`]).
    pub(crate) fn pressed_here(&self, at: Point<Pixels>) -> bool {
        self.0.borrow_mut().pressed_at.take() == Some(at)
    }

    /// A document's selected text, its pieces joined with line breaks.
    pub(crate) fn recorded_text(&self, from: Spot, to: Spot) -> String {
        let state = self.0.borrow();
        let mut out = String::new();
        let last = to.piece.min(state.texts.len().saturating_sub(1));
        for (piece, text) in state
            .texts
            .iter()
            .enumerate()
            .take(last + 1)
            .skip(from.piece)
        {
            let start = if piece == from.piece {
                text.floor_char_boundary(from.offset.min(text.len()))
            } else {
                0
            };
            let end = if piece == to.piece {
                text.floor_char_boundary(to.offset.min(text.len()))
            } else {
                text.len()
            };
            if piece > from.piece {
                out.push_str("\r\n");
            }
            out.push_str(text.get(start..end.max(start)).unwrap_or_default());
        }
        drop(state);
        out
    }
}

/// How far `at` is from `bounds`: up or down first, then sideways.
fn distance(bounds: Bounds<Pixels>, at: Point<Pixels>) -> (Pixels, Pixels) {
    let off = |v: Pixels, low: Pixels, high: Pixels| {
        if v < low {
            low - v
        } else if v > high {
            v - high
        } else {
            Pixels::ZERO
        }
    };
    (
        off(at.y, bounds.top(), bounds.bottom()),
        off(at.x, bounds.left(), bounds.right()),
    )
}

/// The offset in `text`, laid out in `layout`, closest to `at`: on the row at that height (the
/// first or last row above or below the text), at that place across.
fn index_at(layout: &TextLayout, text: &str, at: Point<Pixels>) -> usize {
    let bounds = layout.bounds();
    let line_h = layout.line_height();
    let lines = layout.line_layouts();
    let mut top = bounds.top();
    let mut start = 0;
    for (ix, line) in lines.iter().enumerate() {
        let height = line.size(line_h).height;
        if at.y < top + height || ix + 1 == lines.len() {
            let x = at.x - bounds.left();
            let y = (at.y - top).clamp(Pixels::ZERO, (height - px(1.)).max(Pixels::ZERO));
            let end = (start + line.len()).min(text.len());
            // A line that doesn't wrap is placed as a text box places its caret, so right-to-left
            // text is hit where it is drawn.
            let offset = if line.wrap_boundaries().is_empty() {
                crate::text_input::offset_in_layout(
                    &line.unwrapped_layout,
                    text.get(start..end).unwrap_or_default(),
                    x,
                )
            } else {
                match line.closest_index_for_position(point(x, y), line_h) {
                    Ok(offset) | Err(offset) => offset,
                }
            };
            return text.floor_char_boundary((start + offset).min(text.len()));
        }
        top += height;
        start += line.len() + 1;
    }
    0
}

/// `marks` (in order, apart) with the selected bytes `selected` behind the selection color: the
/// marks are cut where the selection starts and ends.
pub(crate) fn select_highlights(
    marks: Vec<(Range<usize>, HighlightStyle)>,
    selected: Option<Range<usize>>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(selected) = selected.filter(|s| !s.is_empty()) else {
        return marks;
    };
    let color: Hsla = theme::text_selection().into();
    let mut out = Vec::with_capacity(marks.len() + 2);
    // The part of the selection in a stretch with no mark.
    let bare = |from: usize, to: usize, out: &mut Vec<(Range<usize>, HighlightStyle)>| {
        let (start, end) = (from.max(selected.start), to.min(selected.end));
        if start < end {
            out.push((
                start..end,
                HighlightStyle {
                    background_color: Some(color),
                    ..HighlightStyle::default()
                },
            ));
        }
    };
    let mut at = 0;
    for (range, style) in marks {
        bare(at, range.start, &mut out);
        let cuts = [
            range.start,
            selected.start.clamp(range.start, range.end),
            selected.end.clamp(range.start, range.end),
            range.end,
        ];
        for pair in cuts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            if start >= end {
                continue;
            }
            let inside = start >= selected.start && end <= selected.end;
            out.push((
                start..end,
                if inside {
                    HighlightStyle {
                        background_color: Some(color),
                        ..style
                    }
                } else {
                    style
                },
            ));
        }
        at = range.end;
    }
    bare(at, selected.end, &mut out);
    out
}

/// `runs` with the selected bytes `selected` behind the selection color: runs are cut where the
/// selection starts and ends.
pub(crate) fn select_runs(runs: Vec<TextRun>, selected: Option<Range<usize>>) -> Vec<TextRun> {
    let Some(selected) = selected.filter(|s| !s.is_empty()) else {
        return runs;
    };
    let color: Hsla = theme::text_selection().into();
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut at = 0;
    for run in runs {
        let (start, end) = (at, at + run.len);
        at = end;
        let cuts = [
            start,
            selected.start.clamp(start, end),
            selected.end.clamp(start, end),
            end,
        ];
        for pair in cuts.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            if from >= to {
                continue;
            }
            let mut part = run.clone();
            part.len = to - from;
            if from >= selected.start && to <= selected.end {
                part.background_color = Some(color);
            }
            out.push(part);
        }
    }
    out
}

/// A document's piece of text, `text` with its `marks`, which can be selected on `select`'s
/// surface.
pub(crate) fn text_piece(
    select: &TextSelect,
    text: SharedString,
    marks: Vec<(Range<usize>, HighlightStyle)>,
) -> gpui::Div {
    let piece = select.piece(&text);
    let selected = select.range_in(piece, &text);
    let styled = StyledText::new(text.clone()).with_highlights(select_highlights(marks, selected));
    let probe = select.probe(piece, text, styled.layout().clone());
    div().relative().child(styled).child(probe)
}

/// While a selection is dragged past the top or bottom of the text, the text scrolls by as much,
/// so the drag reaches what was out of view. Whether it scrolled.
fn follow_edge(scroll: &ScrollHandle, at: Point<Pixels>) -> bool {
    let view = scroll.bounds();
    let past = if at.y < view.top() {
        at.y - view.top()
    } else if at.y > view.bottom() {
        at.y - view.bottom()
    } else {
        return false;
    };
    let offset = scroll.offset();
    let y = (offset.y - past).clamp(-scroll.max_offset().y, Pixels::ZERO);
    if y == offset.y {
        return false;
    }
    scroll.set_offset(point(offset.x, y));
    true
}

impl PreviewPane {
    /// The text selected in Quick Look (`look`) or in the side pane.
    pub(super) const fn text_select(&self, look: bool) -> &TextSelect {
        if look {
            &self.previewer.look_select
        } else {
            &self.previewer.pane_select
        }
    }

    /// The surface the keys act on: Quick Look while it is open, else the side pane.
    const fn keyed_select(&self) -> &TextSelect {
        self.text_select(self.props.look_open)
    }

    /// Whether some text is selected where the keys act.
    pub(crate) fn has_text_selection(&self) -> bool {
        self.keyed_select().selected().is_some()
    }

    /// Ctrl+C or the menu's Copy: the selected text goes to the clipboard (lines of a long file
    /// that aren't in memory are read first, off the UI thread). Whether there was any.
    pub(in crate::explorer) fn copy_text(&self) -> bool {
        let select = self.keyed_select();
        let Some((from, to)) = select.selected() else {
            return false;
        };
        // What gives the text: `None` when all of a file was asked for and it can't be had.
        let job: Box<dyn FnOnce() -> Option<String> + Send> =
            match self.preview.as_ref().map(|p| &p.body) {
                Some(PreviewBody::Text { doc, .. }) => {
                    let job = doc.copy_job(from, to);
                    Box::new(move || job.run())
                }
                Some(PreviewBody::Markdown(view)) => Box::new(view.copy_job(from, to)),
                Some(_) => {
                    let text = select.recorded_text(from, to);
                    Box::new(move || Some(text))
                }
                None => return false,
            };
        let shell = Arc::clone(&self.services.shell);
        spawn_thread("preview-copy", move || {
            let Some(text) = job() else {
                return;
            };
            if let Err(err) = shell.set_clipboard_text(&text) {
                log::warn!("preview: couldn't copy the selected text: {err}");
            }
        });
        true
    }

    /// The menu's Select all, and the Select all key in Quick Look: all of the text where the
    /// keys act. Whether there was any: a picture, a list or an empty file has none.
    pub(in crate::explorer) fn select_all_text(&mut self, cx: &mut Context<Self>) -> bool {
        let last = match self.preview.as_ref() {
            Some(preview) => match &preview.body {
                PreviewBody::Text { doc, .. } if preview.entry.size > 0 => {
                    (doc.count() > 0).then_some(LAST_PIECE)
                }
                PreviewBody::Markdown(view) => view.has_text().then_some(LAST_PIECE),
                // Only these draw pieces; anything else may still have an earlier item's.
                PreviewBody::Document(_) | PreviewBody::Slides(_) => {
                    self.keyed_select().pieces().checked_sub(1)
                }
                _ => None,
            },
            None => None,
        };
        let Some(last) = last else {
            return false;
        };
        self.keyed_select().select_all(last);
        cx.notify();
        true
    }

    /// Drops the side pane's text selection: Ctrl+C is for the files again.
    pub(in crate::explorer) fn drop_pane_selection(&self, cx: &mut Context<Self>) {
        if self.previewer.pane_select.clear() {
            cx.notify();
        }
    }

    /// A press at `at` somewhere in the pane: unless it was on the text, the selection goes, so
    /// Ctrl+C copies files again.
    pub(in crate::explorer) fn pressed_at(&self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let mut changed = false;
        for select in [&self.previewer.pane_select, &self.previewer.look_select] {
            if !select.pressed_here(at) {
                changed |= select.clear();
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// The text on screen changed: nothing of it is selected.
    pub(super) fn reset_text_selection(&self) {
        self.previewer.pane_select.clear();
        self.previewer.look_select.clear();
    }

    /// The pointer moved with a selection held: it follows, and scrolls the text at its edges.
    fn drag_text(
        &self,
        look: bool,
        event: &MouseMoveEvent,
        scroll: &ScrollHandle,
        cx: &mut Context<Self>,
    ) {
        let select = self.text_select(look);
        if event.pressed_button != Some(MouseButton::Left) {
            select.release();
            return;
        }
        let scrolled = follow_edge(scroll, event.position);
        if select.drag(event.position) || scrolled {
            cx.notify();
        }
    }

    /// `body`, a surface's text (Quick Look's when `look`), made selectable: a press starts a
    /// selection, a drag extends it (also outside the text, which then scrolls), a double click
    /// takes a word, a right click opens the menu with Copy.
    pub(super) fn selectable(
        &self,
        body: AnyElement,
        look: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scroll = if look {
            self.previewer.look_scroll.clone()
        } else {
            self.previewer.scroll.clone()
        };
        let over = scroll.clone();
        // While held, the drag is followed wherever the pointer goes, as a text box does.
        let follow = self.text_select(look).held().then(|| {
            let this = cx.entity();
            canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    let moved = this.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            moved.update(cx, |pane, cx| pane.drag_text(look, e, &scroll, cx));
                        }
                    });
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture && e.button == MouseButton::Left {
                            this.update(cx, |pane, _| pane.text_select(look).release());
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        });
        div()
            .relative()
            .size_full()
            .cursor(gpui::CursorStyle::IBeam)
            .debug_selector(move || String::from(if look { "ql-text" } else { "pane-text" }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let select = this.text_select(look);
                    select.note_press(e.position);
                    if select.press(e.position, e.click_count, e.modifiers.shift) {
                        cx.notify();
                    }
                }),
            )
            // Over the text the drag is followed from the press on, before the frame that adds
            // the listener above is drawn.
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                if this.text_select(look).held() {
                    this.drag_text(look, e, &over, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, _, _| {
                    this.text_select(look).release();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.text_select(look).note_press(e.position);
                    cx.emit(PreviewEvent::TextMenu {
                        position: e.position,
                    });
                }),
            )
            .child(body)
            .children(follow)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bg() -> HighlightStyle {
        HighlightStyle {
            background_color: Some(theme::text_selection().into()),
            ..HighlightStyle::default()
        }
    }

    /// A selection across a mark cuts it: the selected part keeps the mark's color and gets the
    /// selection's background; unmarked selected text gets the background alone.
    #[test]
    fn a_selection_cuts_the_marks_it_crosses() {
        let red = HighlightStyle {
            color: Some(gpui::red()),
            ..HighlightStyle::default()
        };
        let out = select_highlights(vec![(2..6, red)], Some(4..9));
        assert_eq!(
            out,
            [
                (2..4, red),
                (
                    4..6,
                    HighlightStyle {
                        color: Some(gpui::red()),
                        ..bg()
                    }
                ),
                (6..9, bg()),
            ]
        );
        assert_eq!(select_highlights(vec![(2..6, red)], None), [(2..6, red)]);
        assert_eq!(select_highlights(Vec::new(), Some(0..3)), [(0..3, bg())]);
    }

    /// Spots order by piece, then by offset, so a drag upward selects the same text.
    #[test]
    fn a_selection_reads_in_text_order() {
        let select = TextSelect::default();
        {
            let mut state = select.0.borrow_mut();
            state.anchor = Some(Spot {
                piece: 3,
                offset: 2,
            });
            state.head = Spot {
                piece: 1,
                offset: 5,
            };
        }
        let (from, to) = select.selected().expect("a selection");
        assert_eq!((from.piece, to.piece), (1, 3));
        assert_eq!(select.range_in(1, "0123456789"), Some(5..10));
        assert_eq!(select.range_in(2, "abc"), Some(0..3));
        assert_eq!(select.range_in(3, "abcdef"), Some(0..2));
        assert_eq!(select.range_in(4, "abc"), None);
        for text in ["zero", "one-xyz", "two", "three"] {
            select.piece(&SharedString::from(text));
        }
        assert_eq!(select.recorded_text(from, to), "yz\r\ntwo\r\nth");
    }
}
