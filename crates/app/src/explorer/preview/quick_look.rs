// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Quick Look: the card over the dimmed window, its title and bottom bars, and its stage, where
//! images zoom and pan, PDF pages and slides turn, and text reads like an editor.

use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::filetype::{FileKind, file_kind, known_kind};
use arke_core::format::{format_size, type_label};
use arke_core::text::TextEncoding;
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, DispatchPhase, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, SharedString, Window, anchored,
    canvas, deferred, div, img, point, prelude::*, px,
};
use rust_i18n::t;

use super::super::AppEvent;
use super::load::{gzip_summary, shows_pixel_size};
use super::pane::{PreviewEvent, PreviewPane, archive_summary, media_placeholder, preview_icon};
use super::zoom::{
    DOC_ZOOM_NORMAL, actual_size, fit_rect, pinch_notches, shown_rect, visible_part, wheel_notches,
};
use super::{PageTurn, PdfView, Preview, PreviewBody};
use crate::a11y::A11yExt as _;
use crate::splitter::{DragEnd, Splitter};
use crate::theme::{self, UiFont as _};

impl PreviewPane {
    /// Quick Look: a large card over the dimmed window. Images and PDFs sit edge to edge on a
    /// stage; the title bar names the item and holds its actions; the bottom bar shows the keys
    /// and where the item is in the list. Arrow keys still move the cursor and the card follows.
    #[expect(
        clippy::too_many_lines,
        reason = "the card's parts in the order they are drawn, with the status line read out"
    )]
    pub(in crate::explorer) fn render_quick_look(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let leaving = match &self.props.look_leaving {
            _ if self.props.look_open => None,
            Some(id) => Some(id.clone()),
            None => return None,
        };
        let preview = self.preview.as_ref()?;
        let viewport = window.viewport_size();
        // A video in fullscreen: the picture over the whole window, nothing else of Quick Look.
        if leaving.is_none()
            && self.video_fullscreen()
            && let Some(player) = self.video_player(preview, cx)
        {
            return Some(
                deferred(
                    anchored().position(point(px(0.), px(0.))).child(
                        div()
                            .id("ql-video-full")
                            .debug_selector(|| "ql-video-full".into())
                            .occlude()
                            .w(viewport.width)
                            .h(viewport.height)
                            .bg(theme::video_stage())
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .child(player),
                    ),
                )
                .with_priority(2)
                .into_any_element(),
            );
        }
        let size = look_card(viewport);
        // What the title bar says (type, size, pages...), read after the name.
        let meta = crate::a11y::active().then(|| self.look_meta(preview));
        // Moved to another item with the arrows: a screen reader reads the card's new name, but
        // not its description again, so the details are told as well, as when it opened (#795).
        let moved = leaving.is_none() && {
            let mut first = self.look_first.borrow_mut();
            *first.get_or_insert_with(|| preview.path.clone()) != preview.path
        };
        let told = meta.clone().filter(|_| moved);
        let card = div()
            .id("quick-look")
            // An application, not a dialog or a document: NVDA stays in focus mode on it, so the
            // arrows still reach the list (a document or dialog makes it switch to browse mode
            // and eat them).
            .a11y_lazy(gpui::Role::Application, || preview.entry.name.to_string())
            .when_some(meta, gpui::StatefulInteractiveElement::aria_description)
            .a11y_announce(|| told)
            // The keys stay with the list (the arrows move its cursor and the card follows), but
            // a screen reader reads the card while it is open, and the item under the cursor
            // again once it closes (#795).
            .when(
                leaving.is_none(),
                gpui::StatefulInteractiveElement::a11y_focus_override,
            )
            .w(size.width)
            .h(size.height)
            .relative()
            .flex()
            .flex_col()
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .overflow_hidden()
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(self.quick_look_header(preview, cx))
            .child(self.quick_look_middle(preview, window, cx))
            .child(self.quick_look_footer(preview, size.width, cx));
        if let Some(id) = leaving {
            // Dismissed: veil and card fade out together. The veil lets clicks through to the list
            // at once; only the card is covered.
            let veil = div()
                .w(viewport.width)
                .h(viewport.height)
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::scrim_strong())
                .child(crate::motion::inert(card));
            return Some(
                deferred(anchored().position(point(px(0.), px(0.))).child(
                    gpui::AnimationExt::with_animation(veil, id, crate::motion::exit(), |el, t| {
                        crate::motion::slide_out(el, t, 0., 0.)
                    }),
                ))
                .with_priority(2)
                .into_any_element(),
            );
        }
        // The edges are dragged to size the card, by strips around it: the card clips what is in
        // it, and its scrollbar runs up to the edge.
        let card = div().relative().child(card).children(
            [
                LookEdge::Left,
                LookEdge::Right,
                LookEdge::Top,
                LookEdge::Bottom,
            ]
            .map(|edge| self.look_handle(edge, cx)),
        );
        // Where the card sits, in the middle of the window.
        let card_at = Bounds::new(
            point(
                (viewport.width - size.width) / 2.,
                (viewport.height - size.height) / 2.,
            ),
            size,
        );
        // The veil covers the whole window (sidebar and title bar too) and occludes everything
        // under it, so neither the wheel nor clicks reach the list behind.
        let veil = div()
            .id("quick-look-veil")
            .occlude()
            .w(viewport.width)
            .h(viewport.height)
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::scrim_strong())
            // The wheel belongs to Quick Look (it scrolls documents and zooms images); the list
            // must not scroll underneath.
            .on_scroll(|_, _, cx| cx.stop_propagation())
            // Where the press was, against the card as it was then (dragging an edge resizes it
            // under the pointer); seen before the card's own handlers, which may stop it.
            .capture_any_mouse_down(cx.listener(move |this, e: &MouseDownEvent, _, _| {
                this.previewer.look_card_press = card_at.contains(&e.position);
            }))
            .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                // A press on the card that let go on the veil (a drag selecting the card's text)
                // is no click on the veil; one on the strips around it never gets here.
                let on_card = std::mem::take(&mut this.previewer.look_card_press);
                if on_card && matches!(e, ClickEvent::Mouse(_)) {
                    return;
                }
                cx.emit(PreviewEvent::CloseLook);
            }))
            .child(crate::motion::appear(
                card,
                "quick-look-card",
                0.,
                crate::motion::SLIDE_LG,
            ));
        Some(
            deferred(
                anchored()
                    .position(point(px(0.), px(0.)))
                    .child(crate::motion::appear(veil, "quick-look-veil", 0., 0.)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// Between Quick Look's bars: the stage, all of the card's width (the preview is what Quick
    /// Look is for; the details stay one line in the title bar).
    pub(super) fn quick_look_middle(
        &self,
        preview: &Preview,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // A playing video's black stage runs between the bars with no hairlines, like a player.
        let video = self.video_keys_shown(preview);
        div()
            .debug_selector(|| "ql-stage".into())
            .flex_1()
            .min_h_0()
            .relative()
            .when(!video, |d| d.border_y_1().border_color(theme::line()))
            .bg(if video {
                theme::video_stage()
            } else {
                look_backdrop(preview)
            })
            .child(self.quick_look_body(preview, window, cx))
            .children(self.video_note(preview, cx))
            .children(self.doc_zoom_chip(preview, cx))
            .child(Self::look_wheel_capture(cx))
    }

    /// Document zoom chip ("150%"), shown only while zoomed; a click goes back to 100%. Images
    /// have their own.
    pub(super) fn doc_zoom_chip(
        &self,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // A button on its own: its tooltip below it, as in a bar.
        use crate::workspace::TooltipBelowExt as _;
        if self.previewer.zoom.doc == DOC_ZOOM_NORMAL
            || matches!(
                preview.body,
                PreviewBody::Image { .. }
                    | PreviewBody::Loading(_)
                    | PreviewBody::Nothing
                    | PreviewBody::Gzip(_)
            )
        {
            return None;
        }
        let tip = SharedString::from(t!("preview.doc_zoom_tip").into_owned());
        Some(floating(
            div().id("ql-doc-zoom-pill").child(
                div()
                    .id("ql-doc-zoom")
                    .debug_selector(|| "ql-doc-zoom".into())
                    .a11y_button(tip.clone())
                    .h(theme::h_ctl())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::R_FULL)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                    .tooltip_below(tip)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.reset_doc_zoom(cx);
                    }))
                    .child(format!("{:.0}%", self.doc_zoom() * 100.)),
            ),
            true,
        ))
    }

    /// Quick Look's PDF page on the stage, with the page control. Zoomed past fitting, the page
    /// sits in a scroll view: the wheel scrolls it, then turns the page.
    pub(super) fn pdf_look(&self, view: &PdfView, cx: &mut Context<Self>) -> AnyElement {
        let controls = (view.render.pages > 1).then(|| Self::page_controls(view, cx));
        if self.doc_zoom() <= 1. {
            return div()
                .size_full()
                .pt(pdf_pad())
                .px(pdf_pad())
                .pb(pdf_pad_bottom())
                .child(Self::pdf_page_view(
                    &view.render,
                    self.look_pdf_area(),
                    true,
                ))
                .children(controls)
                .into_any_element();
        }
        let page = fit_rect(
            Bounds::new(Point::default(), self.look_pdf_area()),
            view.render.width,
            view.render.height,
        )
        .size;
        let sheet = div()
            .w(page.width)
            .h(page.height)
            .flex_none()
            .rounded(theme::r_4())
            .overflow_hidden()
            .shadow(theme::elev_float())
            .child(img(Arc::clone(&view.render.image)).size_full());
        // Sized explicitly: centered while narrower than the stage, scrolling sideways when wider.
        let width = (page.width + pdf_pad() * 2.).max(self.look_area().width);
        let scroller = div()
            .id("ql-pdf-scroll")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.previewer.look_scroll)
            .child(
                div()
                    .w(width)
                    .flex()
                    .justify_center()
                    .pt(pdf_pad())
                    .px(pdf_pad())
                    .pb(pdf_pad_bottom())
                    .child(sheet),
            )
            .into_any_element();
        div()
            .relative()
            .size_full()
            .child(Self::with_preview_scrollbar(
                scroller,
                &self.previewer.look_scroll,
                &self.previewer.look_scrollbar,
            ))
            .children(controls)
            .into_any_element()
    }

    /// Floating page control over a multi-page PDF: previous, "Page 2 of 14", next.
    pub(super) fn page_controls(view: &PdfView, cx: &mut Context<Self>) -> AnyElement {
        let page = view.pending.map_or(view.page, |(page, _)| page);
        let pages = view.render.pages;
        Self::page_pill(
            t!(
                "preview.page_of",
                page = arke_core::format::format_count(page as usize + 1),
                pages = arke_core::format::format_count(pages as usize)
            )
            .into_owned(),
            (page > 0, page + 1 < pages),
            [
                ("ql-prev-page", t!("preview.prev_page").into_owned()),
                ("ql-next-page", t!("preview.next_page").into_owned()),
            ],
            cx,
        )
    }

    /// Floating previous / `label` / next pill at the bottom of the stage; the buttons turn pages
    /// like ← and →. `can` enables previous and next, `buttons` gives their ids and tooltips.
    pub(in crate::explorer) fn page_pill(
        label: String,
        can: (bool, bool),
        buttons: [(&'static str, String); 2],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [(prev_id, prev_tip), (next_id, next_tip)] = buttons;
        floating(
            div()
                .id("ql-pages")
                .child(super::super::ghost_button(
                    prev_id,
                    crate::assets::Icon::ArrowLeft,
                    can.0,
                    prev_tip,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.turn_pdf_page(PageTurn::Prev, cx);
                    }),
                ))
                .child(
                    div()
                        .min_w(crate::theme::scaled_px(96.))
                        .px(theme::s_4())
                        .flex()
                        .justify_center()
                        .child(label),
                )
                .child(super::super::ghost_button(
                    next_id,
                    crate::assets::Icon::ArrowRight,
                    can.1,
                    next_tip,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.turn_pdf_page(PageTurn::Next, cx);
                    }),
                )),
            false,
        )
    }

    /// Image zoom chip: "Fit · 38%" or the zoom level; a click switches between fit and actual
    /// size, like a click on the image.
    pub(super) fn zoom_chip(
        &self,
        width: u32,
        height: u32,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::workspace::TooltipBelowExt as _;
        let actual = actual_size(width, height, scale);
        let label = if self.previewer.zoom.on {
            format!("{:.0}%", self.previewer.zoom.scale * 100.)
        } else {
            let shown = shown_rect(
                Bounds::new(Point::default(), self.look_area()),
                width,
                height,
                scale,
            );
            let percent = shown.size.width / actual.width * 100.;
            if percent >= 99.5 {
                "100%".to_owned()
            } else {
                format!("{} · {percent:.0}%", t!("preview.zoom_fit"))
            }
        };
        let tip = SharedString::from(t!("preview.zoom_tip").into_owned());
        floating(
            div().id("ql-zoom-pill").child(
                div()
                    .id("ql-zoom")
                    .a11y_button(tip.clone())
                    .h(theme::h_ctl())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::R_FULL)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                    .tooltip_below(tip)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let view = this.previewer.zoom.view.get();
                        this.toggle_zoom(view.center(), window.scale_factor(), cx);
                    }))
                    .child(label),
            ),
            true,
        )
    }

    /// Quick Look title bar: kind icon, name over a details line (type, size, modified...), then
    /// Open, Open with, Show in folder (search results) and Close. A name too long for the bar
    /// shows whole on hover.
    pub(super) fn quick_look_header(
        &self,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // The title bar is a horizontal bar: its tooltips go below what they explain.
        use crate::workspace::TooltipBelowExt as _;
        let name = SharedString::from(arke_core::tree::leaf(&preview.entry.name).to_owned());
        let is_dir = preview.entry.is_dir_like();
        div()
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .pl(theme::s_16())
            .pr(theme::s_8())
            .child(preview_icon(preview, theme::icon_lg()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("ql-name")
                            .truncate()
                            .font_weight(theme::FW_STRONG)
                            .tooltip_below(name.clone())
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle_raised())
                            .child(self.look_meta(preview)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_4())
                    .child(open_button(
                        "ql-open",
                        false,
                        cx.listener(|this, _: &ClickEvent, _, cx| this.look_open(cx)),
                    ))
                    .when(!is_dir, |d| {
                        d.child(super::super::view::buttons::ghost_button_keyed(
                            "ql-open-with",
                            crate::assets::Icon::OpenWith,
                            true,
                            format!("{} (Ctrl+Shift+Enter)", t!("menu.choose_app")),
                            "Ctrl+Shift+Enter",
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                                    cx.emit(PreviewEvent::OpenWith(path));
                                }
                                cx.stop_propagation();
                            }),
                        ))
                    })
                    // In the folder itself the item is already selected behind the card; in search
                    // results, go to it.
                    .when(self.props.search_mode, |d| {
                        d.child(super::super::ghost_button(
                            "ql-reveal",
                            crate::assets::Icon::Folder,
                            true,
                            t!("menu.open_file_location"),
                            cx.listener(|this, _: &ClickEvent, _, _| {
                                if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                                    let _ = this.events_tx.send(AppEvent::RevealPath(path));
                                }
                            }),
                        ))
                    })
                    .child(
                        div()
                            .w(px(1.))
                            .h(theme::s_16())
                            .mx(theme::s_4())
                            .bg(theme::line()),
                    )
                    .child(super::super::view::buttons::ghost_button_keyed(
                        "quick-look-close",
                        crate::assets::Icon::Close,
                        true,
                        format!("{} (Esc)", t!("toast.close")),
                        "Esc",
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PreviewEvent::CloseLook)),
                    )),
            )
    }

    /// The details line under the name: kind, size and what matters for this kind (dimensions,
    /// pages, item count, encoding), then the modified date.
    pub(super) fn look_meta(&self, preview: &Preview) -> String {
        let entry = &preview.entry;
        let mut parts = vec![type_label(entry)];
        match &preview.body {
            PreviewBody::Folder { total, .. } => {
                parts.push(tn!("info.items", *total).into_owned());
                // Everything inside, once worked out.
                if let Some(super::super::sizes::Total::Known(bytes)) = self.folder_total() {
                    parts.push(format_size(bytes));
                }
            }
            PreviewBody::Archive(listing) => parts.push(archive_summary(listing)),
            _ if entry.is_dir_like() => {}
            body => {
                parts.push(format_size(entry.size));
                // A video's frame size and length (#574), once read.
                if let Some(media) = self.media_shown() {
                    if let Some((width, height)) = media.resolution() {
                        parts.push(format!("{width} × {height}"));
                    }
                    // A playing video shows its time and length in its controls instead.
                    if let Some(ms) = media.duration_ms
                        && !self.video_keys_shown(preview)
                    {
                        parts.push(arke_core::media_info::format_duration(ms));
                    }
                }
                match body {
                    PreviewBody::Image { width, height, .. }
                        if shows_pixel_size(&preview.path, entry) =>
                    {
                        parts.push(format!("{width} × {height}"));
                    }
                    PreviewBody::Pdf(view) => {
                        parts.push(tn!("preview.pages_n", view.render.pages as usize).into_owned());
                    }
                    PreviewBody::Slides(view) => {
                        parts.push(tn!("preview.slides_n", view.deck.count).into_owned());
                    }
                    PreviewBody::Workbook(view) => {
                        parts.push(tn!("preview.sheets_n", view.book.names.len()).into_owned());
                    }
                    PreviewBody::Text { encoding, .. } => parts.push(match encoding {
                        TextEncoding::Legacy => t!("preview.encoding_legacy").into_owned(),
                        other => other.label().to_owned(),
                    }),
                    _ => {}
                }
            }
        }
        if let Some(time) = entry.modified {
            parts.push(self.services.shell.format_time(time));
        }
        parts.join(" · ")
    }

    /// Quick Look bottom bar: key hints on the left (when there's room), the item's position with
    /// previous / next on the right.
    pub(super) fn quick_look_footer(
        &self,
        preview: &Preview,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (index, total) = self.props.position;
        let pages = match &preview.body {
            PreviewBody::Pdf(view) => view.render.pages > 1,
            PreviewBody::Slides(view) => view.deck.slides.len() > 1,
            _ => false,
        };
        let video = self.video_keys_shown(preview);
        let audio = self.audio_shown(preview);
        let hint = |keys: &[&'static str], label: String| {
            div()
                .h(theme::h_ctx())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .children(keys.iter().copied().map(crate::components::Keycap::new))
                .child(div().ml(theme::s_2()).child(label))
        };
        let up = -std::f32::consts::FRAC_PI_2;
        div()
            .h(theme::h_ctx())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_16())
            .pl(theme::s_16())
            .pr(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle_raised())
            // One line of hints: those that don't fit, in a language of longer words, wrap below
            // it and out of sight, so the position beside them always shows.
            .child(
                div()
                    .debug_selector(|| "ql-hints".into())
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_wrap()
                    .gap_x(theme::s_16())
                    .overflow_hidden()
                    .when(width >= look_hints_min_w(), |d| {
                        // Pages are turned in a list that goes down, not where items are side by
                        // side.
                        let arrows = if video {
                            Arrows::Seek
                        } else if pages && !self.props.side_by_side {
                            Arrows::Turn
                        } else {
                            Arrows::Step
                        };
                        // Only a picture has a fullscreen.
                        let hints = look_hints(arrows, pages, video && !audio);
                        d.children(hints.into_iter().map(|(keys, label)| hint(keys, label)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_2())
                    .child(super::super::view::buttons::ghost_button_turned(
                        "ql-prev-item",
                        crate::assets::Icon::ChevronRight,
                        up,
                        index.is_some_and(|i| i > 0),
                        format!("{} (↑)", t!("preview.prev_item")),
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(PreviewEvent::Step { forward: false });
                        }),
                    ))
                    .child(
                        div()
                            .min_w(crate::theme::scaled_px(56.))
                            .flex()
                            .justify_center()
                            .text_color(theme::text_muted())
                            .child(
                                t!(
                                    "preview.position",
                                    index =
                                        arke_core::format::format_count(index.map_or(0, |i| i + 1)),
                                    total = arke_core::format::format_count(total)
                                )
                                .into_owned(),
                            ),
                    )
                    .child(div().debug_selector(|| "ql-next-item".into()).child(
                        super::super::view::buttons::ghost_button_turned(
                            "ql-next-item",
                            crate::assets::Icon::ChevronRight,
                            -up,
                            index.is_some_and(|i| i + 1 < total),
                            format!("{} (↓)", t!("preview.next_item")),
                            cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(PreviewEvent::Step { forward: true });
                            }),
                        ),
                    )),
            )
    }

    /// Ctrl+Shift+Enter while Quick Look is open on a file: the app chooser, as its Open with
    /// button gives (#795). Anywhere else the key passes on.
    pub(in crate::explorer) fn look_open_with_key(&mut self, cx: &mut Context<Self>) {
        let path = self
            .preview
            .as_ref()
            .filter(|p| self.props.look_open && !p.entry.is_dir_like())
            .map(|p| p.path.clone());
        match path {
            Some(path) => cx.emit(PreviewEvent::OpenWith(path)),
            None => cx.propagate(),
        }
    }

    /// Quick Look's Open: enter a folder, or open a file with its default app; either way Quick
    /// Look closes.
    pub(super) fn look_open(&mut self, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self
            .preview
            .as_ref()
            .map(|p| (p.path.clone(), p.entry.is_dir_like()))
        else {
            return;
        };
        cx.emit(PreviewEvent::Open {
            path,
            is_dir,
            close_look: true,
        });
    }

    /// A strip just outside one edge of the card, clear of the scrollbars at its edges (#2693):
    /// drag it to size the card (it stays centered, so the edge follows the pointer by half the
    /// size change); a double click puts that side back to automatic. The size is kept app-wide.
    fn look_handle(&self, edge: LookEdge, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let grip = theme::scaled_px(6.);
        let (id, cursor) = match edge {
            LookEdge::Left => ("ql-resize-left", gpui::CursorStyle::ResizeColumn),
            LookEdge::Right => ("ql-resize-right", gpui::CursorStyle::ResizeColumn),
            LookEdge::Top => ("ql-resize-top", gpui::CursorStyle::ResizeRow),
            LookEdge::Bottom => ("ql-resize-bottom", gpui::CursorStyle::ResizeRow),
        };
        let hit = div().absolute().map(|d| match edge {
            LookEdge::Left => d.top_0().bottom_0().left(-grip).w(grip),
            LookEdge::Right => d.top_0().bottom_0().right(-grip).w(grip),
            LookEdge::Top => d.left_0().right_0().top(-grip).h(grip),
            LookEdge::Bottom => d.left_0().right_0().bottom(-grip).h(grip),
        });
        // Drawn on the card's own edge, beside the strip.
        let line = div().absolute().map(|d| match edge {
            LookEdge::Left => d.top_0().bottom_0().left(grip).w(px(2.)),
            LookEdge::Right => d.top_0().bottom_0().right(grip).w(px(2.)),
            LookEdge::Top => d.left_0().right_0().top(grip).h(px(2.)),
            LookEdge::Bottom => d.left_0().right_0().bottom(grip).h(px(2.)),
        });
        Splitter::new(id, cursor)
            .dragging(
                self.previewer
                    .look_drag
                    .is_some_and(|drag| drag.edge == edge),
            )
            .on_start(cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.previewer.look_drag = Some(LookDrag {
                    edge,
                    from: e.position,
                    size: look_card(this.props.screen.0),
                });
                cx.notify();
            }))
            .on_double_click(cx.listener(move |_, _: &MouseDownEvent, _, cx| {
                let (width, height) = crate::prefs::look_size();
                let sized = match edge {
                    LookEdge::Left | LookEdge::Right => (None, height),
                    LookEdge::Top | LookEdge::Bottom => (width, None),
                };
                crate::prefs::set_look_size(sized, cx);
                Self::save_look_size(cx);
                cx.notify();
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let Some(drag) = this.previewer.look_drag else {
                    return;
                };
                let sized = dragged_look(
                    this.props.screen.0,
                    drag.size,
                    drag.edge,
                    e.position - drag.from,
                    crate::prefs::look_size(),
                );
                crate::prefs::set_look_size(sized, cx);
                cx.notify();
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if this.previewer.look_drag.take().is_some() {
                    Self::save_look_size(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }

    /// After dragging a card edge (or resetting it): the size goes to settings, for all windows.
    fn save_look_size(cx: &mut gpui::App) {
        let (width, height) = crate::prefs::stored_look_size();
        log::info!("quick look size: {width:?} x {height:?}");
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |st| {
                    st.look_width = width;
                    st.look_height = height;
                },
                cx,
            );
        });
    }

    /// Invisible layer over Quick Look's stage taking Ctrl+wheel (zoom) and, on PDFs and slides,
    /// the wheel at a page's end (page turns) before the content scrolls (capture phase).
    pub(super) fn look_wheel_capture(cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        canvas(
            |bounds, _, _| bounds,
            move |_, bounds, window, _| {
                // A pinch on a precision touchpad zooms by what the fingers did (#1921).
                let pinched = this.clone();
                window.on_mouse_event(move |e: &gpui::PinchEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !bounds.contains(&e.position) {
                        return;
                    }
                    let scale = window.scale_factor();
                    let used = pinched.update(cx, |this, cx| {
                        if !this.props.look_open {
                            return false;
                        }
                        this.look_zoom_wheel(e.position, pinch_notches(e.delta), scale, cx);
                        true
                    });
                    if used {
                        cx.stop_propagation();
                    }
                });
                window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !bounds.contains(&e.position) {
                        return;
                    }
                    let line = crate::theme::scaled_px(20.);
                    // Set to a screen at a time, a notch is one all the same (three lines here).
                    let delta = e.delta.pixel_delta_by_page(line, line * 3.);
                    let scale = window.scale_factor();
                    let used = this.update(cx, |this, cx| {
                        if !this.props.look_open {
                            return false;
                        }
                        if e.modifiers.control {
                            this.look_zoom_wheel(e.position, wheel_notches(delta.y, line), scale, cx);
                            return true;
                        }
                        this.look_wheel_pages(delta, cx)
                    });
                    if used {
                        cx.stop_propagation();
                    }
                });
            },
        )
        // Pinned to the corner: without insets an absolute box sits where it would flow, below
        // the stage's content.
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// Quick Look body: images fill the stage and zoom with the wheel, toggle actual size on click
    /// and pan by drag; PDF pages sit on the stage with a page control; text reads like an editor;
    /// items without a preview get a large icon and an Open button.
    #[expect(
        clippy::too_many_lines,
        reason = "The image's mouse handling is one chain; the other kinds return early above it"
    )]
    pub(super) fn quick_look_body(
        &self,
        preview: &Preview,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The next item still loading, briefly: the picture before it stays (#1184), rather than
        // an empty stage between the two. Past the grace the placeholder shows as before.
        if let PreviewBody::Loading(since) = preview.body
            && since.elapsed() < super::LOADING_GRACE
            && let Some(leaving) = &self.previewer.leaving
        {
            return self.quick_look_body(leaving, window, cx);
        }
        // The text drawn below is placed anew.
        let select = &self.previewer.look_select;
        select.begin_frame();
        // A video Quick Look plays covers its poster frame once its first frame is in.
        if let Some(player) = self.video_player(preview, cx) {
            return player;
        }
        let open = || {
            open_button(
                "ql-empty-open",
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| this.look_open(cx)),
            )
            .into_any_element()
        };
        let zoom = self.doc_zoom();
        let (width, height, image) = match &preview.body {
            PreviewBody::Image {
                image,
                width,
                height,
                ..
            } => (*width, *height, image),
            PreviewBody::Pdf(view) => return self.pdf_look(view, cx),
            PreviewBody::Text { doc, .. } => {
                let wrap = !Self::is_table_text(preview);
                let text = super::text::code_view(
                    doc,
                    Some(zoom),
                    wrap,
                    &self.previewer.look_scroll,
                    select,
                );
                return Self::with_preview_scrollbars(
                    self.selectable(text, true, cx),
                    &self.previewer.look_scroll,
                    &self.previewer.look_scrollbar,
                    (!wrap).then_some(&self.previewer.look_hscrollbar),
                );
            }
            PreviewBody::Markdown(text, images) => {
                let page = div()
                    .id("preview-markdown")
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .overflow_y_scroll()
                    .track_scroll(&self.previewer.look_scroll)
                    .p(theme::s_24())
                    .child(
                        div()
                            .w_full()
                            // Zoomed text keeps as many words per line, up to the stage's width.
                            .max_w(theme::read_w() * zoom)
                            .px(theme::s_32())
                            .py(theme::s_24())
                            .map(theme::preview_sheet)
                            .rounded(theme::r_12())
                            .child(super::super::markdown_view::markdown_at(
                                text, images, true, zoom, select,
                            )),
                    )
                    .into_any_element();
                return Self::with_preview_scrollbar(
                    self.selectable(page, true, cx),
                    &self.previewer.look_scroll,
                    &self.previewer.look_scrollbar,
                );
            }
            PreviewBody::Gzip(inner) => {
                let detail = format!(
                    "{} · {} · {}",
                    type_label(&preview.entry),
                    format_size(preview.entry.size),
                    gzip_summary(inner)
                );
                return look_empty(
                    preview_icon(preview, theme::icon_hero()),
                    Some(detail.into()),
                    open(),
                );
            }
            PreviewBody::Nothing => {
                let mut detail = type_label(&preview.entry);
                if !preview.entry.is_dir_like() {
                    detail = format!("{detail} · {}", format_size(preview.entry.size));
                }
                return look_empty(
                    preview_icon(preview, theme::icon_hero()),
                    Some(detail.into()),
                    open(),
                );
            }
            PreviewBody::Cloud => {
                return look_empty(
                    gpui::svg()
                        .path(crate::assets::Icon::Cloud.path())
                        .size(theme::icon_hero() / 2.)
                        .text_color(theme::text_subtle())
                        .into_any_element(),
                    Some(t!("preview.cloud").into_owned().into()),
                    open(),
                );
            }
            PreviewBody::Unreadable(reason) => {
                return look_empty(
                    preview_icon(preview, theme::icon_hero()),
                    Some(reason.clone()),
                    open(),
                );
            }
            PreviewBody::Locked => {
                return look_empty(
                    gpui::svg()
                        .path(crate::assets::Icon::Lock.path())
                        .size(theme::icon_hero() / 2.)
                        .text_color(theme::text_subtle())
                        .into_any_element(),
                    Some(t!("preview.locked").into_owned().into()),
                    Self::password_button("ql-password", true, cx),
                );
            }
            PreviewBody::Document(doc) => {
                let text = super::office::document_at(
                    doc,
                    Some(zoom),
                    &self.previewer.look_scroll,
                    select,
                );
                return Self::with_preview_scrollbar(
                    self.selectable(text, true, cx),
                    &self.previewer.look_scroll,
                    &self.previewer.look_scrollbar,
                );
            }
            PreviewBody::Workbook(view) => {
                return div()
                    .size_full()
                    .p(theme::s_8())
                    .child(self.workbook_look(view, cx))
                    .into_any_element();
            }
            PreviewBody::Slides(view) => {
                let slides = self.slides_look(view, cx);
                return self.selectable(slides, true, cx);
            }
            // Pictures, video frames, PDFs and slides wait on the stage with the same pulsing
            // frame as the side pane: bars would flash where the picture lands.
            PreviewBody::Loading(since) if media_loading(&preview.path, &preview.entry) => {
                return div()
                    .size_full()
                    .p(theme::s_8())
                    .child(media_placeholder(*since, &preview.path, &preview.entry))
                    .into_any_element();
            }
            PreviewBody::Loading(_) | PreviewBody::Folder { .. } | PreviewBody::Archive(_) => {
                let body = match &preview.body {
                    PreviewBody::Archive(listing) => {
                        Self::archive_list_at(listing, Some(zoom), &self.previewer.look_scroll)
                    }
                    PreviewBody::Folder { entries, total } => Self::folder_list_at(
                        &preview.path,
                        entries,
                        *total,
                        Some(zoom),
                        &self.previewer.look_scroll,
                        // Clickable as in the pane: a click enters the folder (Quick Look
                        // closes with it).
                        Some(cx),
                    ),
                    _ => Self::preview_body(
                        preview,
                        &self.previewer.look_scroll,
                        (
                            Rc::clone(&self.previewer.look_scrollbar),
                            Rc::clone(&self.previewer.look_hscrollbar),
                        ),
                        (self.look_area(), window.scale_factor()),
                        select,
                    ),
                };
                let body = if Self::scrolls(&preview.body) {
                    Self::with_preview_scrollbar(
                        body,
                        &self.previewer.look_scroll,
                        &self.previewer.look_scrollbar,
                    )
                } else {
                    body
                };
                return div()
                    .size_full()
                    .p(theme::s_8())
                    .child(body)
                    .into_any_element();
            }
        };
        let view = Rc::clone(&self.previewer.zoom.view);
        let capture = canvas(move |bounds, _, _| view.set(bounds), |_, (), _, _| {})
            .absolute()
            .size_full();
        // A zoomed-in SVG drawn again at the size shown: the part of it that is there goes over
        // the picture that stands in, which is left out where the part covers what is visible (its
        // transparent parts would show the coarse one through).
        let mut sharp = None;
        let picture = if self.previewer.zoom.on {
            let zoom = &self.previewer.zoom;
            let content = self.zoomed_size(width, height, window.scale_factor());
            let source = zoom.full.clone().unwrap_or_else(|| Arc::clone(image));
            if let Some(drawn) = &zoom.svg.sharp {
                let at = |part: f32, whole: Pixels| whole * part;
                sharp = Some(
                    img(Arc::clone(&drawn.image))
                        .absolute()
                        .left(zoom.pan.x + at(drawn.part[0], content.width))
                        .top(zoom.pan.y + at(drawn.part[1], content.height))
                        .w(at(drawn.part[2] - drawn.part[0], content.width))
                        .h(at(drawn.part[3] - drawn.part[1], content.height))
                        .into_any_element(),
                );
            }
            let visible = visible_part(zoom.pan, content, zoom.view.get().size);
            if zoom
                .svg
                .sharp
                .as_ref()
                .is_some_and(|drawn| drawn.covers(visible))
            {
                div().into_any_element()
            } else {
                img(source)
                    .absolute()
                    .left(zoom.pan.x)
                    .top(zoom.pan.y)
                    .w(content.width)
                    .h(content.height)
                    .into_any_element()
            }
        } else {
            // Compute the fit rect ourselves; GPUI's img sizes by the image ratio and crops
            // portrait photos.
            let area = Bounds::new(Point::default(), self.look_area());
            let fit = shown_rect(area, width, height, window.scale_factor());
            img(Arc::clone(image))
                .absolute()
                .left(fit.origin.x)
                .top(fit.origin.y)
                .w(fit.size.width)
                .h(fit.size.height)
                .into_any_element()
        };
        let stage = div()
            .id("ql-image")
            .debug_selector(|| "ql-image".into())
            .relative()
            .size_full()
            .overflow_hidden()
            .when(self.previewer.zoom.on, |d| d.cursor(gpui::CursorStyle::OpenHand))
            .when(!self.previewer.zoom.on, |d| d.cursor(gpui::CursorStyle::PointingHand))
            .child(capture)
            .child(picture)
            .children(sharp)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.previewer.zoom.press = Some((e.position, e.position));
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                let Some((start, last)) = this.previewer.zoom.press else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.previewer.zoom.press = None;
                    return;
                }
                if this.previewer.zoom.on {
                    this.pan_zoom(e.position - last, window.scale_factor(), cx);
                }
                this.previewer.zoom.press = Some((start, e.position));
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| {
                    let Some((start, _)) = this.previewer.zoom.press.take() else {
                        return;
                    };
                    let moved = e.position - start;
                    if moved.x.abs() < crate::theme::scaled_px(4.) && moved.y.abs() < crate::theme::scaled_px(4.) {
                        this.toggle_zoom(e.position, window.scale_factor(), cx);
                    }
                    cx.stop_propagation();
                }),
            )
            // Wheel zooms around the pointer (like image viewers). Windows reports a wheel notch as
            // three lines by default, so three lines (or the same distance in touchpad pixels)
            // make one zoom step.
            .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                let line = crate::theme::scaled_px(20.);
                let delta = e.delta.pixel_delta_by_page(line, line * 3.);
                let notches = wheel_notches(delta.y, line);
                this.wheel_zoom(e.position, notches, window.scale_factor(), cx);
                cx.stop_propagation();
            }));
        div()
            .relative()
            .size_full()
            .child(stage)
            .child(self.zoom_chip(width, height, window.scale_factor(), cx))
            .into_any_element()
    }
}

/// Quick Look card size for a window: most of it, keeping a margin on every side, and no larger
/// than [`theme::ql_max_w()`] × [`theme::ql_max_h()`] on big screens; or the size the user dragged
/// it to ([`crate::prefs::look_size`]).
pub(crate) fn look_card(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    look_card_sized(viewport, crate::prefs::look_size())
}

/// Smallest card the user can drag Quick Look to.
fn look_min() -> gpui::Size<Pixels> {
    gpui::size(theme::scaled_px(360.), theme::scaled_px(240.))
}

/// [`look_card`] with the user's size (`None`: automatic) for each side. A dragged side keeps its
/// margin but not the cap on big screens, and stays within [`look_min`] and the window.
pub(crate) fn look_card_sized(
    viewport: gpui::Size<Pixels>,
    user: (Option<Pixels>, Option<Pixels>),
) -> gpui::Size<Pixels> {
    let side = |total: Pixels, max: Pixels, user: Option<Pixels>, min: Pixels| {
        let margin = (total * (1. - LOOK_SHARE) / 2.).max(theme::ql_margin());
        let room = (total - margin * 2.).max(px(1.));
        match user {
            Some(user) => user.max(min).min(room),
            None => room.min(max),
        }
    };
    gpui::size(
        side(viewport.width, theme::ql_max_w(), user.0, look_min().width),
        side(
            viewport.height,
            theme::ql_max_h(),
            user.1,
            look_min().height,
        ),
    )
}

/// One of the card's four edges, which are dragged to size it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::explorer) enum LookEdge {
    Left,
    Right,
    Top,
    Bottom,
}

/// A drag of one of the card's edges: where the pointer pressed, and the card's size then.
#[derive(Clone, Copy, Debug)]
pub(in crate::explorer) struct LookDrag {
    edge: LookEdge,
    from: Point<Pixels>,
    size: gpui::Size<Pixels>,
}

/// The user's size after dragging `edge` by `delta` from a card of `start`. The card is centered, so
/// its edge follows the pointer when the size changes by twice the move. Only the dragged side
/// changes; the other keeps what `user` has.
pub(in crate::explorer) fn dragged_look(
    viewport: gpui::Size<Pixels>,
    start: gpui::Size<Pixels>,
    edge: LookEdge,
    delta: Point<Pixels>,
    user: (Option<Pixels>, Option<Pixels>),
) -> (Option<Pixels>, Option<Pixels>) {
    match edge {
        LookEdge::Left | LookEdge::Right => {
            let grow = if edge == LookEdge::Right {
                delta.x
            } else {
                -delta.x
            };
            let card = look_card_sized(viewport, (Some(start.width + grow * 2.), None));
            (Some(card.width), user.1)
        }
        LookEdge::Top | LookEdge::Bottom => {
            let grow = if edge == LookEdge::Bottom {
                delta.y
            } else {
                -delta.y
            };
            let card = look_card_sized(viewport, (None, Some(start.height + grow * 2.)));
            (user.0, Some(card.height))
        }
    }
}

/// Quick Look's stage (between the title and bottom bars and their hairlines) for a window.
pub(super) fn look_stage(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    let card = look_card(viewport);
    gpui::size(
        card.width,
        (card.height - theme::h_bar() - theme::h_ctx() - px(2.)).max(px(1.)),
    )
}

/// What sits behind Quick Look's content: the darker stage for images, PDFs and pages to read (so
/// they read edge to edge, or as a sheet), paper for text and code, the card itself for lists and
/// empty states.
pub(super) fn look_backdrop(preview: &Preview) -> gpui::Rgba {
    match &preview.body {
        // Pages to read sit on the stage too, as a sheet (see the Markdown and document bodies).
        PreviewBody::Image { .. }
        | PreviewBody::Pdf(_)
        | PreviewBody::Slides(_)
        | PreviewBody::Markdown(..)
        | PreviewBody::Document(_) => theme::stage(),
        PreviewBody::Loading(_) if media_loading(&preview.path, &preview.entry) => theme::stage(),
        PreviewBody::Text { .. } => theme::surface(),
        _ => theme::overlay(),
    }
}

/// Kinds Quick Look shows on the darker stage (images, PDF pages, slides).
pub(super) fn on_stage(entry: &Entry) -> bool {
    matches!(file_kind(entry), FileKind::Image | FileKind::Pdf)
        || arke_core::office::office_kind(&entry.name)
            == Some(arke_core::office::OfficeKind::Presentation)
}

/// Media that waits behind a picture-shaped placeholder: what lands on the stage as a picture
/// (images, PDF pages, slides) and a video, which lands as its frame.
pub(super) fn media_loading(path: &std::path::Path, entry: &Entry) -> bool {
    on_stage(entry) || known_kind(path, entry) == FileKind::Video
}

/// A pill floating at the bottom of Quick Look's stage (page control, zoom). It occludes, so
/// clicks on it don't reach the image underneath.
/// `end` puts it in the bottom-right corner instead of the middle.
pub(super) fn floating(pill: gpui::Stateful<gpui::Div>, end: bool) -> AnyElement {
    div()
        .absolute()
        .bottom(theme::s_12())
        .left_0()
        .right_0()
        .px(theme::s_12())
        .flex()
        .when(end, gpui::Styled::justify_end)
        .when(!end, gpui::Styled::justify_center)
        .child(
            pill.occlude()
                .h(theme::h_ctl() + theme::s_4())
                .p(theme::s_2())
                .flex()
                .items_center()
                .gap(theme::s_2())
                .rounded(theme::R_FULL)
                .bg(theme::overlay())
                .shadow(theme::elev_float())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted()),
        )
        .into_any_element()
}

/// "Open" text button (Quick Look's title bar and its empty states); `primary` fills it with the
/// accent.
pub(super) fn open_button(
    id: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    use crate::components::{Button, ButtonSize, ButtonVariant};
    let button = Button::new(id, t!("menu.open").into_owned());
    let button = if primary {
        button
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Regular)
    } else {
        button
    };
    // Enter does the same (`look_open`'s key), which a screen reader is told with the button.
    button
        .into_div()
        .aria_keyshortcuts("Enter")
        .on_click(on_click)
}

/// Quick Look's empty states: the kind icon large, a title, an optional detail line, and an Open
/// button.
pub(super) fn look_empty(
    icon: AnyElement,
    detail: Option<SharedString>,
    open: AnyElement,
) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_8())
        .px(theme::s_24())
        .child(div().mb(theme::s_8()).child(icon))
        .child(
            div()
                .text_size(theme::fs_15())
                .font_weight(theme::FW_STRONG)
                .child(t!("preview.no_preview").into_owned()),
        )
        .children(detail.map(|detail| {
            div()
                .max_w(theme::tooltip_max_w())
                .text_center()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle_raised())
                .child(detail)
        }))
        .child(div().mt(theme::s_12()).child(open))
        .into_any_element()
}

/// What Left and Right do in Quick Look.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrows {
    /// Go to the previous and next item, as Up and Down.
    Step,
    /// Turn pages.
    Turn,
    /// Seek in a video or a song.
    Seek,
}

/// The key hints of the bottom bar: keys, and what they do. `pages`: there are some to turn;
/// `fullscreen`: a picture that can fill the screen.
fn look_hints(
    arrows: Arrows,
    pages: bool,
    fullscreen: bool,
) -> Vec<(&'static [&'static str], String)> {
    let step: &[&str] = if arrows == Arrows::Step {
        &["←", "→", "↑", "↓"]
    } else {
        &["↑", "↓"]
    };
    let mut hints = vec![(step, t!("preview.ql_key_move"))];
    if pages {
        let keys: &[&str] = if arrows == Arrows::Turn {
            &["←", "→", "PgUp", "PgDn"]
        } else {
            &["PgUp", "PgDn"]
        };
        hints.push((keys, t!("preview.ql_key_pages")));
    }
    // A video plays and pauses with K (Space still closes Quick Look).
    if arrows == Arrows::Seek {
        hints.push((&["K"], t!("preview.ql_key_play")));
        hints.push((&["←", "→"], t!("preview.ql_key_seek")));
    }
    if fullscreen {
        hints.push((&["F"], t!("preview.ql_key_fullscreen")));
    }
    hints.push((&["Enter"], t!("menu.open")));
    hints.push((&["Esc"], t!("toast.close")));
    hints
        .into_iter()
        .map(|(keys, label)| (keys, label.into_owned()))
        .collect()
}

/// Smallest card width that still shows the key hints next to the position.
pub(super) fn look_hints_min_w() -> gpui::Pixels {
    crate::theme::scaled_px(640.)
}
/// Share of the window Quick Look takes (before the margin and size caps).
pub(super) const LOOK_SHARE: f32 = 0.88;
/// Room around a PDF page on the stage; below it the floating page control sits clear of the page.
pub(super) fn pdf_pad() -> gpui::Pixels {
    theme::s_24()
}
pub(super) fn pdf_pad_bottom() -> gpui::Pixels {
    crate::theme::scaled_px(56.)
}
