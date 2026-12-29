// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Markdown preview layout: draws the rows of a document (`markdown.rs`) the way GitHub shows a
//! README: styled inline text, headings with rules, nested and task lists, quotes, tables and
//! highlighted code. Links open with Ctrl+click. The text of each block can be selected and copied
//! (`select.rs`). Only the rows on screen, and about as much above and below it, are laid out;
//! how tall the others are is estimated until they are (`heights.rs`).

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use arke_core::markdown::{Align, Inline, Style};
use gpui::{
    AnyElement, App, FontStyle, FontWeight, InteractiveText, ObjectFit, Pixels, ScrollHandle,
    SharedString, StrikethroughStyle, StyledText, TextRun, UnderlineStyle, div, img, prelude::*,
    px, svg,
};

use super::MdImage;
use super::heights::{Edge, Plan, height_probe, placed};
use super::markdown::{
    CodeRow, Content, Extent, Gap, MdLayout, MdView, Page, Part, Row, Shown, TableRow, Wrap,
    WrapKind,
};
use super::select::{TextSelect, select_highlights, select_runs};
use super::text::FIRST_ROWS;
use crate::assets::Icon;
use crate::theme::{self, UiFont as _};

/// What the heights of rows are counted in: pixels alone would add up to a visible error over a
/// screen of rows.
const UNIT: Pixels = px(1. / 64.);
/// Room a byte of text takes on average, in ems, for estimating where lines wrap.
const BYTE_EM: f32 = 0.5;

/// A Markdown document that scrolls with `scroll`, its text selectable on `select`'s surface. In
/// Quick Look, with its text scaled by `zoom` (Ctrl+wheel), it is a page in the middle of the
/// stage with bigger text; in the pane (`None`) it fills the frame.
pub(super) fn markdown(
    view: &MdView,
    zoom: Option<f32>,
    scroll: &ScrollHandle,
    select: &TextSelect,
) -> AnyElement {
    let area = div()
        .id("preview-markdown")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll);
    let Some(zoom) = zoom else {
        let pad = theme::s_12();
        let width = scroll.bounds().size.width - pad * 2. - px(2.);
        return area
            .p(pad)
            .map(theme::preview_sheet)
            .child(rows(view, None, (pad, width), scroll, select))
            .into_any_element();
    };
    let (stage, side, above) = (theme::s_24(), theme::s_32(), theme::s_24());
    // Zoomed text keeps as many words per line, up to the stage's width.
    let page = theme::read_w() * zoom;
    let width = (scroll.bounds().size.width - stage * 2.).min(page) - side * 2. - px(2.);
    area.flex()
        .flex_col()
        .items_center()
        .p(stage)
        .child(
            div()
                .w_full()
                .max_w(page)
                .px(side)
                .py(above)
                .map(theme::preview_sheet)
                .rounded(theme::r_12())
                .child(rows(
                    view,
                    Some(zoom),
                    (stage + above, width),
                    scroll,
                    select,
                )),
        )
        .into_any_element()
}

/// The rows on screen, in room as tall as all of them. The first one starts `above` below the top
/// of the scrolled area, and they are about `width` wide (nothing or less while it isn't known).
fn rows(
    view: &MdView,
    zoom: Option<f32>,
    (above, width): (Pixels, Pixels),
    scroll: &ScrollHandle,
    select: &TextSelect,
) -> AnyElement {
    view.begin_frame();
    let (large, zoom) = (zoom.is_some(), zoom.unwrap_or(1.));
    let body = if large {
        theme::fs_15()
    } else {
        theme::fs_13()
    } * zoom;
    let page = view.page();
    let metrics = Metrics {
        body,
        width: width.max(Pixels::ZERO).round(),
        large,
        zoom,
        whole: view.is_whole(),
    };
    let (plan, ests) = plan_frame(view, &page, metrics, above, scroll);
    let layout = Layout {
        view,
        metrics,
        select,
        scroll,
        plan: &plan,
        count: page.rows.len(),
    };
    placed(&plan, UNIT, |range| {
        range
            .map(|ix| layout.row(ix, &page.rows[ix], ests[ix - plan.start]))
            .collect()
    })
    .ui_font()
    .text_size(body)
    .text_color(theme::text())
    .into_any_element()
}

/// Brings the model of the rows' heights up to date and picks the rows to lay out, with the
/// estimate of each. Near the end of what was read of the file, the rest is asked for.
fn plan_frame(
    view: &MdView,
    page: &Page,
    metrics: Metrics,
    above: Pixels,
    scroll: &ScrollHandle,
) -> (Plan, Vec<u32>) {
    let est = |ix: usize| page.rows.get(ix).map_or(0, |row| metrics.estimate(row));
    let mut layout = view.layout(metrics.large).borrow_mut();
    let MdLayout {
        metrics: known,
        heights,
    } = &mut *layout;
    if *known != Some(metrics) {
        let was = known.map(|old| {
            heights.anchor_top(&|ix| page.rows.get(ix).map_or(0, |row| old.estimate(row)))
        });
        heights.restart(page.rows.len(), was, None, &est);
        *known = Some(metrics);
    }
    heights.forget_far(&est);
    let units = |length: Pixels| (length.max(Pixels::ZERO) / UNIT) as u64;
    let at = units(heights.scrolled(scroll, UNIT) - above);
    // From the last frame; unknown (zero) in the first.
    let tall = scroll.bounds().size.height;
    let screen = if tall > Pixels::ZERO {
        units(tall)
    } else {
        FIRST_ROWS * units(line_height(metrics.body))
    };
    // As much again on both sides: a turn of the wheel shows rows whose heights are known.
    let plan = heights.plan(at, screen, screen, &est);
    if tall > Pixels::ZERO && at + screen * 2 > plan.total {
        view.want_rest();
    }
    let ests = (plan.start..plan.end).map(est).collect();
    (plan, ests)
}

/// The height of a line of text of this size, as GPUI works it out.
fn line_height(size: Pixels) -> Pixels {
    gpui::phi().to_pixels(size.into(), size).round().max(px(1.))
}

/// What the estimates of the rows' heights are made from.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Metrics {
    /// Size of the text
    body: Pixels,
    /// Width of the page; zero while it isn't known
    width: Pixels,
    large: bool,
    /// Text scale; `body` already includes it
    zoom: f32,
    /// All of the file is in the page
    whole: bool,
}

impl Metrics {
    /// How tall `row` probably is, in [`UNIT`]s. The pictures in it don't count: which of them
    /// are shown changes as they come in.
    fn estimate(&self, row: &Row) -> u32 {
        let inside: Pixels = row
            .wraps()
            .map(|wrap| match wrap.kind {
                WrapKind::Quote => theme::s_12() + px(2.),
                _ => theme::s_16() + theme::s_8(),
            })
            .fold(Pixels::ZERO, |sum, indent| sum + indent);
        let width = self.width - inside;
        let gap = row.gap.map_or(Pixels::ZERO, |(_, gap)| self.gap(gap));
        let height = match &row.content {
            Content::Heading {
                level, first, last, ..
            } => {
                let above = if *first && *level > 1 {
                    theme::s_8()
                } else {
                    Pixels::ZERO
                };
                let below = if *last && *level <= 2 {
                    theme::s_6() + px(1.)
                } else {
                    Pixels::ZERO
                };
                above + text_height(row.extent, self.heading_size(*level), width) + below
            }
            Content::Text(_) => text_height(row.extent, self.body, width),
            Content::Code(code) => {
                let width = width - theme::s_12() * 2.;
                let mut height = text_height(row.extent, self.code_size(), width);
                if code.first {
                    height += theme::s_8();
                    if !code.lang.is_empty() {
                        height += theme::s_8() + line_height(theme::fs_11() * self.zoom);
                    }
                }
                if code.last {
                    height += theme::s_8();
                }
                height
            }
            Content::Rule => theme::s_4() * 2. + px(1.),
            Content::Cells(cells) => {
                let width = width / cells.cells.len().max(1) as f32 - theme::s_8() * 2.;
                text_height(row.extent, self.body, width) + theme::s_6() * 2. + px(1.)
            }
            Content::Empty => line_height(self.body),
        };
        ((gap + height) / UNIT).round() as u32
    }

    fn gap(&self, gap: Gap) -> Pixels {
        match gap {
            Gap::Page if self.large => theme::s_16(),
            Gap::Page => theme::s_12(),
            Gap::Quote => theme::s_8(),
            Gap::List if self.large => theme::s_6(),
            Gap::List => theme::s_4(),
        }
    }

    /// Headings step down in size, then in color ([`Layout::heading`]).
    fn heading_size(&self, level: u8) -> Pixels {
        match (level, self.large) {
            (1, _) | (2, true) => theme::fs_20() * self.zoom,
            (2, false) | (3, true) => theme::fs_15() * self.zoom,
            _ => self.body,
        }
    }

    fn code_size(&self) -> Pixels {
        let size = if self.large {
            theme::fs_13()
        } else {
            theme::fs_12()
        };
        size * self.zoom
    }
}

/// How tall `text` of size `size` probably is in lines `width` wide.
fn text_height(text: Extent, size: Pixels, width: Pixels) -> Pixels {
    let wrapped = if width > Pixels::ZERO {
        (size * BYTE_EM * text.bytes as f32 / width).ceil()
    } else {
        1.
    };
    line_height(size) * wrapped.max(text.lines as f32)
}

/// Text color of a block: quotes are muted.
#[derive(Clone, Copy)]
enum Tone {
    Normal,
    Quoted,
}

impl Tone {
    fn color(self) -> gpui::Rgba {
        match self {
            Self::Normal => theme::text(),
            Self::Quoted => theme::text_muted(),
        }
    }
}

/// Draws the rows of a frame.
struct Layout<'a> {
    view: &'a MdView,
    metrics: Metrics,
    /// Where the text's pieces are kept for selecting and copying.
    select: &'a TextSelect,
    scroll: &'a ScrollHandle,
    plan: &'a Plan,
    /// Rows in the document.
    count: usize,
}

impl Layout<'_> {
    /// Row `ix` with the quotes and items around it, whose estimated height is `est`.
    fn row(&self, ix: usize, row: &Row, est: u32) -> AnyElement {
        #[cfg(test)]
        super::text::note_built_row();
        let quoted = row.wraps().any(|wrap| matches!(wrap.kind, WrapKind::Quote));
        let tone = if quoted { Tone::Quoted } else { Tone::Normal };
        let mut element = match &row.content {
            Content::Heading {
                level,
                text,
                first,
                last,
            } => self.heading(*level, (row.piece, text), (*first, *last)),
            Content::Text(text) => self.text(row.piece, text, theme::fw_text(), tone),
            Content::Code(code) => self.code(row.piece, code),
            Content::Rule => div()
                .py(theme::s_4())
                .child(div().h(px(1.)).bg(theme::line()))
                .into_any_element(),
            Content::Cells(cells) => self.cells(row.piece, cells),
            Content::Empty => div().into_any_element(),
        };
        // From the inside out: the room above goes inside the wraps shared with the row before.
        let mut depth = row.depth();
        let gap = |element: AnyElement, depth: usize| match row.gap {
            Some((at, gap)) if at == depth => div()
                .pt(self.metrics.gap(gap))
                .child(element)
                .into_any_element(),
            _ => element,
        };
        for wrap in row.wraps() {
            element = wrapped(wrap, wrap.first == ix, gap(element, depth));
            depth -= 1;
        }
        div()
            .relative()
            .debug_selector(move || format!("md-row-{ix}"))
            .child(gap(element, depth))
            .child(self.probe(ix, est))
            .into_any_element()
    }

    /// Records how tall row `ix` was laid out.
    fn probe(&self, ix: usize, est: u32) -> impl IntoElement + use<> {
        let layout = Rc::clone(self.view.layout(self.metrics.large));
        let edge = Edge::of(ix, self.plan, self.count, self.scroll);
        height_probe(edge, move |height| {
            let height = (height / UNIT).round() as u32;
            layout.borrow_mut().heights.record(ix, height, est)
        })
    }

    /// `#` and `##` get a rule below, like GitHub; the rest step down in size and color.
    fn heading(
        &self,
        level: u8,
        (piece, text): (usize, &Part),
        (first, last): (bool, bool),
    ) -> AnyElement {
        let tone = if level >= 4 {
            Tone::Quoted
        } else {
            Tone::Normal
        };
        div()
            .when(level > 1 && first, |d| d.pt(theme::s_8()))
            .child(
                div()
                    .when(level <= 2 && last, |d| {
                        d.pb(theme::s_6()).border_b_1().border_color(theme::line())
                    })
                    .text_size(self.metrics.heading_size(level))
                    .child(self.text(piece, text, theme::FW_STRONG, tone)),
            )
            .into_any_element()
    }

    /// Lines of a card with the language on top and colored code below; long lines wrap.
    fn code(&self, piece: usize, code: &CodeRow) -> AnyElement {
        let highlights = code
            .marks
            .iter()
            .map(|(range, token)| {
                (
                    range.clone(),
                    gpui::HighlightStyle {
                        color: Some(theme::code_color(*token).into()),
                        ..gpui::HighlightStyle::default()
                    },
                )
            })
            .collect();
        let start = code.range.start;
        let text = SharedString::from(code.whole[code.range.clone()].to_owned());
        let selected = self.selected(piece, &code.whole, start, text.len());
        let styled =
            StyledText::new(text.clone()).with_highlights(select_highlights(highlights, selected));
        let layout = styled.layout().clone();
        let probe = self
            .select
            .probe_row(piece, code.whole.clone(), start, text, layout);
        theme::framed_part(div(), code.first, code.last)
            .bg(theme::wash())
            .when(!code.lang.is_empty(), |d| {
                d.child(
                    div()
                        .px(theme::s_12())
                        .pt(theme::s_8())
                        .text_size(theme::fs_11() * self.metrics.zoom)
                        .text_color(theme::text_subtle())
                        .child(code.lang.clone()),
                )
            })
            .child(
                div()
                    .px(theme::s_12())
                    .when(code.first, |d| d.pt(theme::s_8()))
                    .when(code.last, |d| d.pb(theme::s_8()))
                    .font_family(theme::mono_font())
                    .text_size(self.metrics.code_size())
                    .child(div().relative().child(styled).child(probe)),
            )
            .into_any_element()
    }

    /// A row of a table: the header on a light wash, rules between rows and columns, cells aligned
    /// as the separator line says.
    fn cells(&self, piece: usize, row: &TableRow) -> AnyElement {
        let weight = if row.header {
            theme::FW_STRONG
        } else {
            theme::fw_text()
        };
        let cells = row.cells.iter().enumerate().map(|(ix, cell)| {
            let align = row.aligns.get(ix).copied().unwrap_or(Align::None);
            div()
                .flex_1()
                .min_w_0()
                .px(theme::s_8())
                .py(theme::s_6())
                // Text alignment, not flex justification: a long cell wraps inside
                // its column instead of spilling into the next one (#547).
                .when(align == Align::Center, gpui::Styled::text_center)
                .when(align == Align::Right, gpui::Styled::text_right)
                .when(ix > 0, |d| d.border_l_1().border_color(theme::line()))
                .children(
                    cell.as_ref()
                        .map(|cell| self.text(piece + ix, cell, weight, Tone::Normal)),
                )
        });
        theme::framed_part(div(), row.first(), row.last)
            .flex()
            .when(!row.goes_on, gpui::Styled::border_t_1)
            .when(row.header, |d| d.bg(theme::wash()))
            .children(cells)
            .into_any_element()
    }

    /// The bytes that are selected of a text `len` long that starts at `start` in piece `piece`,
    /// whose text is `whole`.
    fn selected(
        &self,
        piece: usize,
        whole: &str,
        start: usize,
        len: usize,
    ) -> Option<Range<usize>> {
        let selected = self.select.range_in(piece, whole)?;
        let part = selected.start.max(start)..selected.end.min(start + len);
        (part.start < part.end).then(|| part.start - start..part.end - start)
    }

    /// Inline text, piece `piece`; a picture that was read from the file's folder (#554) is drawn
    /// where its description was, ending the line it is in. Pictures alone in a paragraph (badges,
    /// a row of screenshots) sit side by side and wrap. Without a picture shown this is
    /// [`Self::text_plain`].
    fn text(&self, piece: usize, part: &Part, weight: FontWeight, tone: Tone) -> AnyElement {
        let inline = &part.text;
        let shown: Vec<(&Range<usize>, Shown)> = inline
            .images
            .iter()
            .filter_map(|image| Some((&image.range, self.view.picture(&image.src)?)))
            .collect();
        let whole = part.whole();
        let start = part.start();
        if shown.is_empty() {
            return self.text_plain((piece, &whole, start), inline, weight, tone);
        }
        let mut parts = Vec::new();
        let mut only_pictures = true;
        let mut at = 0;
        for (range, picture) in shown {
            let before = inline.slice(at..range.start.max(at));
            if !before.is_blank() {
                only_pictures = false;
                parts.push(self.text_plain((piece, &whole, start + at), &before, weight, tone));
            }
            parts.push(match picture {
                Shown::Picture(picture) => {
                    let size = (picture.width, picture.height);
                    self.picture(Some(&picture), size)
                }
                Shown::Room(width, height) => self.picture(None, (width, height)),
            });
            at = range.end;
        }
        let after = inline.slice(at..inline.text.len());
        if !after.is_blank() {
            only_pictures = false;
            parts.push(self.text_plain((piece, &whole, start + at), &after, weight, tone));
        }
        div()
            .flex()
            .gap(theme::s_8())
            .when(only_pictures, |d| d.flex_row().flex_wrap().items_start())
            .when(!only_pictures, gpui::Styled::flex_col)
            .children(parts)
            .into_any_element()
    }

    /// A picture at its own size, at most as wide as the page; `None` leaves the room for it.
    fn picture(&self, picture: Option<&MdImage>, (width, height): (u32, u32)) -> AnyElement {
        let ratio = width as f32 / (height as f32).max(1.);
        div()
            .w_full()
            .max_w(px(width as f32) * self.metrics.zoom)
            .rounded(theme::r_4())
            .overflow_hidden()
            .child(match picture {
                Some(picture) => img(Arc::clone(&picture.image))
                    .w_full()
                    .aspect_ratio(ratio)
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                None => div().w_full().aspect_ratio(ratio).into_any_element(),
            })
            .into_any_element()
    }

    /// Inline text in runs: bold, italic, struck, code on a wash, links underlined in the accent
    /// color (Ctrl+click opens them; a tooltip says so). It is the part from `start` on of the
    /// selectable piece `piece`, whose text is `whole`.
    fn text_plain(
        &self,
        (piece, whole, start): (usize, &SharedString, usize),
        inline: &Inline,
        weight: FontWeight,
        tone: Tone,
    ) -> AnyElement {
        let mut runs = Vec::with_capacity(inline.runs.len());
        let mut link_ranges = Vec::new();
        let mut link_targets = Vec::new();
        let mut at = 0;
        for run in &inline.runs {
            let style = run.style;
            runs.push(text_run(run.len, style, weight, tone));
            if let Some(link) = style.link
                && let Some(url) = inline.links.get(link)
            {
                link_ranges.push(at..at + run.len);
                link_targets.push(url.clone());
            }
            at += run.len;
        }
        let text = SharedString::from(inline.text.clone());
        let selected = self.selected(piece, whole, start, text.len());
        let styled = StyledText::new(text.clone()).with_runs(select_runs(runs, selected));
        let layout = styled.layout().clone();
        let probe = self
            .select
            .probe_row(piece, whole.clone(), start, text, layout);
        if link_ranges.is_empty() {
            return div()
                .relative()
                .child(styled)
                .child(probe)
                .into_any_element();
        }
        // The same text has the same id wherever it is scrolled to.
        let id = (SharedString::from(format!("md-text-{piece}")), start);
        let targets = Rc::new(link_targets);
        let ranges = link_ranges.clone();
        let tips = Rc::clone(&targets);
        let linked = InteractiveText::new(id, styled)
            .on_click(link_ranges, move |ix, window, cx| {
                if window.modifiers().control
                    && let Some(url) = targets.get(ix)
                {
                    open_link(url, cx);
                }
            })
            .tooltip(move |at, window, cx| {
                let ix = ranges.iter().position(|r| r.contains(&at))?;
                let url = tips.get(ix)?;
                let tip = t!("preview.md_link_tip", url = url).into_owned();
                Some(crate::workspace::Tooltip::view(tip, window, cx))
            });
        div()
            .relative()
            .child(linked)
            .child(probe)
            .into_any_element()
    }
}

/// `element` in a quote or an item; `first` when it starts it, which is where the marker shows.
fn wrapped(wrap: &Wrap, first: bool, element: AnyElement) -> AnyElement {
    let written = |text: String| {
        div()
            .text_color(theme::text_subtle())
            .child(text)
            .into_any_element()
    };
    let marker = match wrap.kind {
        WrapKind::Quote => {
            return div()
                .pl(theme::s_12())
                .border_l_2()
                .border_color(theme::line_strong())
                .child(element)
                .into_any_element();
        }
        WrapKind::Task(done) => task_box(done),
        WrapKind::Numbered(number) => written(format!("{number}.")),
        WrapKind::Item => written("•".into()),
    };
    div()
        .flex()
        .gap(theme::s_8())
        .child(
            div()
                .flex_none()
                .min_w(theme::s_16())
                .flex()
                .justify_end()
                // Further rows are as far in as the first, without the marker.
                .when(!first, |d| d.h(px(0.)).overflow_hidden())
                .child(marker),
        )
        .child(div().flex_1().min_w_0().child(element))
        .into_any_element()
}

fn text_run(len: usize, style: Style, weight: FontWeight, tone: Tone) -> TextRun {
    let mut font = theme::ui_font_at(if style.strong {
        theme::FW_STRONG
    } else {
        weight
    });
    if style.code {
        font.family = theme::mono_font();
    }
    if style.emph {
        font.style = FontStyle::Italic;
    }
    let color = if style.link.is_some() {
        theme::signal()
    } else if style.image {
        theme::text_subtle()
    } else {
        tone.color()
    };
    TextRun {
        len,
        font,
        color: color.into(),
        background_color: style.code.then(|| theme::wash_strong().into()),
        underline: style.link.map(|_| UnderlineStyle {
            thickness: px(1.),
            color: Some(theme::signal().into()),
            wavy: false,
        }),
        strikethrough: style.strike.then(|| StrikethroughStyle {
            thickness: px(1.),
            color: Some(color.into()),
        }),
    }
}

/// `[x]` / `[ ]` drawn like Arke's check boxes (`components::Checkbox`'s box: 16 px, the strong
/// line's edge).
fn task_box(done: bool) -> AnyElement {
    div()
        .mt(theme::s_2())
        .size(theme::icon())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .border_1()
        .when(done, |d| {
            d.bg(theme::signal()).border_color(theme::signal())
        })
        .when(!done, |d| d.border_color(theme::line_strong()))
        .when(done, |d| {
            d.child(
                svg()
                    .path(Icon::Check.path())
                    .size(theme::icon_sm())
                    .text_color(theme::on_signal()),
            )
        })
        .into_any_element()
}

/// Opens web and mail links in the default program; other targets (relative paths, `file:`) are
/// left alone.
fn open_link(url: &str, cx: &mut App) {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
    {
        crate::workspace::update_page::open_url(url, cx);
    }
}
