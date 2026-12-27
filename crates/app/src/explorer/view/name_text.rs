// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! An item's name with the words a search found marked (#1133, #1331).
//!
//! The text is laid out, cut off and drawn as any name is: one run, so a marked name is as wide as
//! it was and cut off where it was. The marks are a wash painted under it, over the glyphs that
//! draw the words, which are read from the layout the text is drawn from; nothing is shaped for
//! them. GPUI's own highlights (the background of a run) don't do here: they follow the glyphs from
//! left to right, and a right-to-left name has them the other way round.
//!
//! - A name cut off ends with "…", which stands for what is missing: it is marked when some of a
//!   word is in there.
//! - A glyph that draws several letters (a ligature, an emoji of several parts) is marked whole.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, SharedString, Style, TextAlign, TextLayout,
    Window, WrapBoundary, fill, point, relative, size,
};

use crate::theme;

/// The name as shown, and the bytes of it to mark.
pub(in crate::explorer) struct NameText {
    name: SharedString,
    found: Vec<Range<usize>>,
    wash: gpui::Rgba,
    whole: Option<Rc<Cell<bool>>>,
}

impl NameText {
    /// `name` with `found` marked in `wash`.
    pub(super) const fn new(
        name: SharedString,
        found: Vec<Range<usize>>,
        wash: gpui::Rgba,
    ) -> Self {
        Self {
            name,
            found,
            wash,
            whole: None,
        }
    }

    /// Sets `whole` as it is laid out in its place: whether nothing of the name is cut off.
    pub(super) fn telling(mut self, whole: Option<Rc<Cell<bool>>>) -> Self {
        self.whole = whole;
        self
    }

    /// The name in the middle of all the width there is, `tag` right before its letters.
    pub(super) fn beside(self, tag: impl IntoElement) -> TaggedName {
        TaggedName {
            tag: tag.into_any_element(),
            name: self,
        }
    }

    /// Paints the marks under the text laid out as `layout`.
    fn paint_marks(&self, layout: &TextLayout, window: &mut Window) {
        let shown = layout.text();
        let kept = kept(&shown, &self.name);
        let missing = kept < self.name.len() && self.found.iter().any(|mark| mark.end > kept);
        let marked = |bytes: Range<usize>| {
            if bytes.start >= kept {
                return missing;
            }
            self.found
                .iter()
                .any(|mark| mark.start < bytes.end && bytes.start < mark.end)
        };
        let bounds = layout.bounds();
        let row_h = layout.line_height();
        let align = window.text_style().text_align;
        let (mut top, mut line_start) = (bounds.top(), 0);
        for line in layout.line_layouts() {
            let shaped = &line.unwrapped_layout;
            let mut glyphs: Vec<(Pixels, usize)> = Vec::new();
            let mut rows = vec![Pixels::ZERO];
            for (run_ix, run) in shaped.runs.iter().enumerate() {
                for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                    let here = WrapBoundary { run_ix, glyph_ix };
                    if line.wrap_boundaries.contains(&here) {
                        rows.push(glyph.position.x);
                    }
                    glyphs.push((glyph.position.x, line_start + glyph.index));
                }
            }
            let line_end = line_start + shaped.len;
            // As high as the letters, not the line.
            let height = (shaped.ascent + shaped.descent).min(row_h);
            for (row, span) in spans(glyphs, &rows, shaped.width, line_end, marked) {
                let row_w = rows.get(row + 1).copied().unwrap_or(shaped.width) - rows[row];
                let left = match align {
                    TextAlign::Left => bounds.left(),
                    TextAlign::Center => bounds.left() + (bounds.size.width - row_w) / 2.,
                    TextAlign::Right => bounds.right() - row_w,
                };
                let origin = point(
                    left + span.start,
                    top + row_h * row as f32 + (row_h - height) / 2.,
                );
                let mark = Bounds::new(origin, size(span.end - span.start, height));
                window.paint_quad(fill(mark, self.wash).corner_radii(theme::r_4()));
            }
            top += row_h * rows.len() as f32;
            // Past the line and the line break after it.
            line_start = line_end + 1;
        }
    }
}

impl Element for NameText {
    type RequestLayoutState = TextLayout;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, TextLayout) {
        self.name.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut TextLayout,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.name
            .prepaint(id, inspector_id, bounds, layout, window, cx);
        if let Some(whole) = &self.whole {
            whole.set(kept(&layout.text(), &self.name) == self.name.len());
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut TextLayout,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if !self.found.is_empty() {
            self.paint_marks(layout, window);
        }
        self.name
            .paint(id, inspector_id, bounds, layout, &mut (), window, cx);
    }
}

/// A centered name and the tag before it ([`NameText::beside`]). The name stands where it would
/// without the tag: as much is kept free after it as the tag takes before it, less what the tag
/// may stand out into the tile's margin (`s_4`). The tag is placed by the letters as they are
/// drawn, which on several lines are narrower than the room they wrap in.
pub(super) struct TaggedName {
    tag: AnyElement,
    name: NameText,
}

/// The name's place in the layout, and how wide the tag is.
pub(super) struct TaggedLayout {
    id: LayoutId,
    name: TextLayout,
    tag_w: Pixels,
}

impl Element for TaggedName {
    type RequestLayoutState = TaggedLayout;
    type PrepaintState = Bounds<Pixels>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, TaggedLayout) {
        let tag = self
            .tag
            .layout_as_root(AvailableSpace::min_size(), window, cx);
        let (name_id, name) = self.name.request_layout(id, inspector_id, window, cx);
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.min_size.height = tag.height.into();
        let aside = tag.width - theme::s_4();
        style.padding.left = aside.into();
        style.padding.right = aside.into();
        let state = TaggedLayout {
            id: name_id,
            name,
            tag_w: tag.width,
        };
        (window.request_layout(style, [name_id], cx), state)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut TaggedLayout,
        window: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let room = window.layout_bounds(layout.id);
        self.name
            .prepaint(id, inspector_id, room, &mut layout.name, window, cx);
        let letters = letters_w(&layout.name).min(room.size.width);
        let left = room.center().x - letters / 2. - layout.tag_w;
        let at = window.pixel_snap_point(point(left, bounds.top()));
        self.tag.prepaint_at(at, window, cx);
        room
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        layout: &mut TaggedLayout,
        room: &mut Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.tag.paint(window, cx);
        self.name.paint(
            id,
            inspector_id,
            *room,
            &mut layout.name,
            &mut (),
            window,
            cx,
        );
    }
}

/// How wide the widest row of a text is as drawn. The layout's own width is that of the room it
/// wraps in once there are several rows.
fn letters_w(layout: &TextLayout) -> Pixels {
    let lines = layout.line_layouts().into_iter().map(|line| {
        let shaped = &line.unwrapped_layout;
        let starts = line.wrap_boundaries.iter().filter_map(|at| {
            let glyph = shaped.runs.get(at.run_ix)?.glyphs.get(at.glyph_ix)?;
            Some(glyph.position.x)
        });
        widest(starts, shaped.width)
    });
    lines.fold(Pixels::ZERO, Pixels::max)
}

/// The widest row of a line `width` long whose rows after the first start at `starts`.
fn widest(starts: impl Iterator<Item = Pixels>, width: Pixels) -> Pixels {
    let mut from = Pixels::ZERO;
    let mut most = Pixels::ZERO;
    for to in starts.chain([width]) {
        most = most.max(to - from);
        from = to;
    }
    most
}

/// How much of `name`, in bytes, `shown` starts with: all of it, or what is left before the "…"
/// of a name cut off.
fn kept(shown: &str, name: &str) -> usize {
    shown
        .chars()
        .zip(name.chars())
        .take_while(|(shown, name)| shown == name)
        .map(|(c, _)| c.len_utf8())
        .sum()
}

/// The stretches of a line whose glyphs are `marked`: the row each is on and from where to where
/// on it. `glyphs` are the line's, with their left edges and the bytes they start to draw; `rows`
/// where each row of the line starts, all of them laid one after the other up to `width`, and
/// `end` the byte the line ends at. `marked` is asked with the bytes a glyph draws, which run to
/// the next glyph's in the text, whichever side of it that one is drawn.
fn spans(
    mut glyphs: Vec<(Pixels, usize)>,
    rows: &[Pixels],
    width: Pixels,
    end: usize,
    marked: impl Fn(Range<usize>) -> bool,
) -> Vec<(usize, Range<Pixels>)> {
    let mut starts: Vec<usize> = glyphs.iter().map(|&(_, start)| start).collect();
    starts.sort_unstable();
    starts.dedup();
    // Runs of both directions may come out of their order on the line.
    glyphs.sort_by_key(|&(x, _)| x);
    let mut out: Vec<(usize, Range<Pixels>)> = Vec::new();
    for (k, &(x, start)) in glyphs.iter().enumerate() {
        let next = starts.partition_point(|&other| other <= start);
        if !marked(start..starts.get(next).copied().unwrap_or(end)) {
            continue;
        }
        let row = rows.partition_point(|&from| from <= x).saturating_sub(1);
        let right = glyphs.get(k + 1).map_or(width, |&(next, _)| next);
        let from = rows.get(row).copied().unwrap_or_default();
        let (left, right) = (x - from, right - from);
        match out.last_mut() {
            Some((last, span)) if *last == row && span.end == left => span.end = right,
            _ => out.push((row, left..right)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    /// Glyphs 10 px apart in the order drawn, each with the byte it starts at.
    fn line(starts: &[usize]) -> Vec<(Pixels, usize)> {
        let mut x = px(0.);
        starts
            .iter()
            .map(|&start| {
                let left = x;
                x += px(10.);
                (left, start)
            })
            .collect()
    }

    /// The spans of a line of `starts` ending at byte `end`, in whole pixels, `mark` marked.
    fn marked(
        starts: &[usize],
        rows: &[f32],
        end: usize,
        mark: Range<usize>,
    ) -> Vec<(usize, i32, i32)> {
        let rows: Vec<Pixels> = rows.iter().map(|&x| px(x)).collect();
        let width = px(starts.len() as f32 * 10.);
        spans(line(starts), &rows, width, end, |bytes| {
            mark.start < bytes.end && bytes.start < mark.end
        })
        .into_iter()
        .map(|(row, span)| {
            let whole = |x: Pixels| f32::from(x) as i32;
            (row, whole(span.start), whole(span.end))
        })
        .collect()
    }

    #[test]
    fn glyphs_are_marked_where_they_are_drawn() {
        // "abcdef", "cd" marked.
        let ltr = [0, 1, 2, 3, 4, 5];
        assert_eq!(marked(&ltr, &[0.], 6, 2..4), [(0, 20, 40)]);
        assert_eq!(marked(&ltr, &[0.], 6, 4..6), [(0, 40, 60)], "up to the end");
        // Letters of two bytes drawn from right to left: the second of five is the fourth from
        // the left.
        let rtl = [8, 6, 4, 2, 0];
        assert_eq!(marked(&rtl, &[0.], 10, 2..4), [(0, 30, 40)]);
        assert_eq!(marked(&rtl, &[0.], 10, 0..4), [(0, 30, 50)]);
        // A glyph of three letters is marked whole.
        assert_eq!(marked(&[0, 1, 4], &[0.], 5, 2..3), [(0, 10, 20)]);
        // Two rows: the mark goes on at the start of the second.
        assert_eq!(marked(&ltr, &[0., 30.], 6, 2..4), [(0, 20, 30), (1, 0, 10)]);
        assert!(marked(&ltr, &[0.], 6, 6..6).is_empty());
    }

    /// Latin and right-to-left words in one name: each is marked in its place, which may be apart.
    #[test]
    fn a_word_across_both_directions_is_marked_in_two_places() {
        // "ab" and three letters of two bytes, drawn "ab" then the letters from the right.
        let mixed = [0, 1, 6, 4, 2];
        assert_eq!(marked(&mixed, &[0.], 8, 1..4), [(0, 10, 20), (0, 40, 50)]);
        // The same runs reported out of their order on the line.
        let mut glyphs = line(&mixed);
        glyphs.rotate_left(2);
        let found = spans(glyphs, &[px(0.)], px(50.), 8, |bytes| bytes.start == 6);
        assert_eq!(found, [(0, px(20.)..px(30.))]);
    }

    #[test]
    fn the_widest_row_is_what_counts() {
        let of = |starts: &[f32], width| widest(starts.iter().map(|&x| px(x)), px(width));
        assert_eq!(of(&[], 40.), px(40.));
        assert_eq!(of(&[30.], 90.), px(60.));
        assert_eq!(of(&[50.], 90.), px(50.));
    }

    #[test]
    fn a_name_cut_off_keeps_the_bytes_before_the_ellipsis() {
        assert_eq!(kept("report.txt", "report.txt"), 10);
        assert_eq!(kept("repo…", "report.txt"), 4);
        assert_eq!(kept("报告…", "报告 2026.docx"), 6);
        // A dash starts with the same byte as the ellipsis.
        assert_eq!(kept("a…", "a–b"), 1);
    }
}
