// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The preview as an entity of its own: what it shows, its reads, Quick Look's zoom and video,
//! and the side pane it draws. The pane it belongs to (an `Explorer`) keeps its
//! [`PreviewProps`] current, tells it which item to show ([`PreviewPane::show`]), and does what
//! it asks through [`PreviewEvent`]s: opening the item, moving to another one, closing Quick Look,
//! saving the boundary the user dragged.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::archive::{ArchiveListing, archive_kind};
use arke_core::filetype::{FileKind, known_kind};
use arke_core::format::{format_size, type_label};
use arke_core::text::TextEncoding;
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels,
    Point, SharedString, Window, div, img, prelude::*, px,
};
use rust_i18n::t;

use super::super::details::DateTexts;
use super::super::sizes::Total;
use super::super::{AppEvent, Services, entry_icon, kind_icon, typed_icon};
use super::load::{PdfCache, gzip_summary, shows_pixel_size};
use super::quick_look::media_loading;
use super::select::TextSelect;
use super::zoom::{DOC_ZOOM_NORMAL, Zoom, actual_size, fit_rect, shown_rect};
use super::{LOADING_GRACE, PdfPage, Preview, PreviewBody, SKELETON_PULSE};
use crate::a11y::A11yExt as _;
use crate::scrollbar::ScrollbarDrag;
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// What the preview draws from its pane's state, which the pane keeps current
/// ([`PreviewPane::set_props`]).
#[derive(Clone, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag mirrors one independent piece of the pane's state; the preview compares them, not a state machine"
)]
pub(crate) struct PreviewProps {
    /// Quick Look is open.
    pub(crate) look_open: bool,
    /// Quick Look was dismissed and fades out: the animation id of its ghost.
    pub(crate) look_leaving: Option<gpui::ElementId>,
    /// The window's size and scale factor.
    pub(crate) screen: (gpui::Size<Pixels>, f32),
    /// Width of the side preview drawn into: the pane's own, or a split tab's shared one.
    pub(crate) width: Pixels,
    /// The side preview is the pane's own, with a line along its left edge (a split tab's shared
    /// one sits on its own paper instead).
    pub(crate) bordered: bool,
    /// The list shows search results: the item's folder isn't the one on screen.
    pub(crate) search_mode: bool,
    /// What a folder's contents leave out and how they are ordered: the list's own.
    pub(crate) show_hidden: bool,
    /// The version of the hiding rules the list was made by (dot names, protected files).
    pub(crate) hidden_rules: u32,
    pub(crate) sort: arke_core::SortSpec,
    /// The cursor's place in the list and the list's length, for Quick Look's bottom bar.
    pub(crate) position: (Option<usize>, usize),
    /// The list's items sit side by side: Left and Right go to the next one, not to a page.
    pub(crate) side_by_side: bool,
    /// The item's own icon, for an item with nothing to preview (#1138).
    pub(crate) icon: PreviewIcon,
}

/// What the side preview shows for an item it has nothing else to show of (#1138): the icon the
/// list draws for it (a program's or a shortcut's own, Windows' icon for its type), at the
/// preview's size, from the shared media cache, which the pane asks for it after its list.
/// Compared by the pictures' identity, so the props stay cheap to compare.
#[derive(Clone, Default)]
pub(crate) struct PreviewIcon {
    /// The item it is for.
    pub(crate) path: Option<PathBuf>,
    /// The item's icon, once loaded.
    pub(crate) image: Option<Arc<gpui::RenderImage>>,
    /// With Arke's icons, the default app's icon that the type icon wears in a corner (#280).
    pub(crate) badge: Option<Arc<gpui::RenderImage>>,
}

impl PartialEq for PreviewIcon {
    fn eq(&self, other: &Self) -> bool {
        let same =
            |a: &Option<Arc<gpui::RenderImage>>, b: &Option<Arc<gpui::RenderImage>>| match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
        self.path == other.path
            && same(&self.image, &other.image)
            && same(&self.badge, &other.badge)
    }
}

/// How big the preview draws an item's own icon (#1138): about File Explorer's preview, which
/// shows a program's largest icon.
pub(in crate::explorer) fn preview_icon_size() -> Pixels {
    crate::theme::scaled_px(128.)
}

/// How big the preview draws Arke's icon for an item with nothing to preview.
pub(in crate::explorer) fn nothing_icon_size() -> Pixels {
    crate::theme::scaled_px(64.)
}

/// What the preview asks of the pane it belongs to: the list, navigation and the item's commands
/// are the pane's. The Explorer subscribes to these.
pub(crate) enum PreviewEvent {
    /// Open the item: enter a folder, or open a file with its default app. Quick Look closes
    /// first when `close_look`.
    Open {
        path: PathBuf,
        is_dir: bool,
        close_look: bool,
    },
    /// Open with: the system's app chooser for `path`.
    OpenWith(PathBuf),
    /// Ask for the password of the archive this file is in.
    GivePassword(PathBuf),
    /// Copy the item's path.
    CopyPath { path: PathBuf, is_dir: bool },
    /// The item's Properties.
    Properties { path: PathBuf, is_dir: bool },
    /// A row of a previewed folder was clicked: enter `dir` and select `name` there.
    EnterSelecting { dir: PathBuf, name: Arc<str> },
    /// Quick Look's previous or next button: the item before or after the cursor.
    Step { forward: bool },
    /// Quick Look's Close, or a click on the veil around it.
    CloseLook,
    /// A press on the boundary under the preview's frame, which goes no further: what a press
    /// anywhere in the preview does (it leaves the path and filter boxes, and in split view the
    /// side becomes the active one).
    Pressed,
    /// The boundary under the frame was dragged or reset: its share is to be saved.
    SplitMoved,
    /// A right click on the previewed text, at `position` (window coordinates): the menu with
    /// Copy and Select all.
    TextMenu { position: Point<Pixels> },
}

/// The preview of one pane: the item on screen, its reads, scrolling, zoom and video. It redraws
/// on its own when a read lands; its pane redraws it when the props change.
pub(crate) struct PreviewPane {
    /// What it draws from its pane's state.
    pub(super) props: PreviewProps,
    /// The file system and the shell, which the reads go through.
    pub(super) services: Services,
    /// Where background reads send their results: the pane's channel, whose events the pane hands
    /// on to the preview (`Explorer::preview_result`).
    pub(super) events_tx: flume::Sender<AppEvent>,
    /// The item shown, and what was read of it.
    pub(crate) preview: Option<Preview>,
    /// The reads, scrolling, zoom and dividers.
    pub(crate) previewer: Previewer,
    /// Dates as the details show them (see `details.rs`), kept for the minute they were made in.
    dates: std::cell::RefCell<DateTexts>,
    /// The item Quick Look opened on, while it is open: once the arrows move it to another one,
    /// screen readers are told that one's details too, not only its name (#795).
    pub(super) look_first: std::cell::RefCell<Option<PathBuf>>,
    /// Redraws when the display preferences it draws from change: the boundary's place, dates
    /// and size units.
    _redraw: Vec<gpui::Subscription>,
}

impl gpui::EventEmitter<PreviewEvent> for PreviewPane {}

impl PreviewPane {
    pub(in crate::explorer) fn new(
        services: Services,
        events_tx: flume::Sender<AppEvent>,
        cx: &mut Context<Self>,
    ) -> Self {
        PdfCache::register_droppable(cx);
        Self {
            props: PreviewProps::default(),
            services,
            events_tx,
            preview: None,
            previewer: Previewer::new(),
            dates: std::cell::RefCell::default(),
            look_first: std::cell::RefCell::default(),
            _redraw: crate::redraw::follow(
                crate::redraw::Stores::PREFS | crate::redraw::Stores::TAGS,
                cx,
            ),
        }
    }

    /// The pane's state the preview draws from changed, or may have: redraws only if it did.
    pub(in crate::explorer) fn set_props(&mut self, props: PreviewProps, cx: &mut Context<Self>) {
        // Quick Look closed: the next time it opens, it opens on another first item.
        if !props.look_open {
            self.look_first.get_mut().take();
        }
        if self.props != props {
            let hides = |p: &PreviewProps| (p.show_hidden, p.hidden_rules);
            let hiding_changed = hides(&self.props) != hides(&props);
            self.props = props;
            // A folder's contents are listed again, as the list itself is.
            let folder = self
                .preview
                .as_ref()
                .filter(|p| hiding_changed && p.entry.is_dir_like())
                .map(|p| (p.path.clone(), p.entry.clone()));
            if let Some((path, entry)) = folder {
                self.start_preview(path, entry, self.pdf_target(), cx);
            }
            cx.notify();
        }
    }

    /// The item on screen, and what was read of it.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    /// A date as the details show it.
    pub(super) fn date_text(
        &self,
        time: Option<std::time::SystemTime>,
        full: bool,
    ) -> SharedString {
        let Some(time) = time else {
            return SharedString::default();
        };
        self.dates
            .borrow_mut()
            .text(time, full, self.services.shell.as_ref())
    }

    /// Nothing to show: the item goes, and with it its pictures on the GPU.
    pub(in crate::explorer) fn clear(&mut self, cx: &mut Context<Self>) {
        // Called on every render of a pane with nothing to show: only a preview that goes
        // redraws, or the pane would be asked to draw again each frame.
        if self.preview.is_some() {
            self.set_preview(None, cx);
            cx.notify();
        }
    }

    /// The pane stops showing a preview (a split tab's side that no longer hosts the shared
    /// one): the read on the way is dropped too, so a late result can't land anywhere.
    pub(in crate::explorer) fn forget(&mut self, cx: &mut Context<Self>) {
        self.previewer.drop_read();
        self.clear(cx);
    }

    /// Quick Look is closed (and done fading): back to normal zoom, and the item goes unless the
    /// side preview shows it (`keep`).
    pub(in crate::explorer) fn after_look(&mut self, keep: bool, cx: &mut Context<Self>) {
        self.previewer.look_select.clear();
        self.reset_zoom(cx);
        self.previewer.zoom.doc = DOC_ZOOM_NORMAL;
        self.previewer.zoom.wheel = 0.;
        if !keep {
            self.set_preview(None, cx);
        }
        cx.notify();
    }

    /// The details of the item on screen, for screen readers: its name and details.
    pub(in crate::explorer) fn a11y_description(&self, cx: &gpui::App) -> Option<String> {
        let preview = self.preview.as_ref()?;
        let details: Vec<String> = self
            .preview_details(preview, cx)
            .into_iter()
            .map(|(key, value)| format!("{key}: {value}"))
            .collect();
        Some(crate::a11y::item_label(&preview.entry.name, &details))
    }

    /// The boundary under the frame is being dragged.
    #[cfg(test)]
    pub(crate) fn split_held(&self) -> bool {
        self.previewer.dragging()
    }
}

/// The preview pane's and Quick Look's own state: the read in flight, the boundary under the
/// pane's frame, the scroll positions and scrollbars of both, Quick Look's zoom and the PDF pages
/// kept. Only the preview's modules change it; tests read the scroll handles and the generation.
pub(crate) struct Previewer {
    /// Bumped by every read; a result of an older one is dropped when it arrives.
    pub(crate) generation: u64,
    pub(super) task: Option<gpui::Task<()>>,
    /// The unpacking of a file in an archive for the read in flight: it stops when that isn't
    /// wanted any more.
    pub(super) unpacking: Arc<crate::shell::OpProgress>,
    /// A file in an archive that was previewed from a copy on the disk, and the copy.
    pub(super) unpacked: Option<(PathBuf, PathBuf)>,
    /// Quick Look actual-size mode.
    pub(super) zoom: Zoom,
    /// Recently rendered PDF pages, so paging back and moving between files is instant.
    pub(super) pdf_cache: PdfCache,
    /// The previewed video's or audio file's details, and the read they came from.
    pub(super) media: Option<(u64, arke_core::media_info::MediaDetails)>,
    /// The previewed program's version, and the read it came from.
    pub(super) program: Option<(u64, crate::shell::ProgramVersion)>,
    /// The video Quick Look plays (#37), its sound, and the change to the sound about to be
    /// written to the settings.
    pub(super) video: Option<super::video::VideoView>,
    pub(super) sound: super::video::Sound,
    pub(super) sound_save: Option<gpui::Task<()>>,
    /// The video's fullscreen: asked for, and carried out on the window.
    pub(super) full: super::video::FullScreen,
    /// Height the pane's frame got at the last layout (less than asked for in a short window), so
    /// a PDF's pages fit what is shown.
    pub(super) frame_h: Rc<Cell<Option<Pixels>>>,
    /// Where the pane's content frame and column were drawn, and the drag of the boundary between
    /// the frame and the details below it.
    pub(super) split: Rc<Cell<PaneSplit>>,
    /// The pane's details, which scroll (with a scrollbar) in a window too short for them.
    pub(super) info_scroll: (gpui::ScrollHandle, ScrollbarDrag),
    /// Scroll position and scrollbars of the pane's scrollable content (text, folders, archives);
    /// the sideways one is for previews wider than their frame (sheets, CSV).
    pub(crate) scroll: gpui::ScrollHandle,
    pub(super) scrollbar: ScrollbarDrag,
    pub(super) hscrollbar: ScrollbarDrag,
    /// The same for Quick Look.
    pub(crate) look_scroll: gpui::ScrollHandle,
    pub(super) look_scrollbar: ScrollbarDrag,
    pub(super) look_hscrollbar: ScrollbarDrag,
    /// The text selected in the pane and in Quick Look (#273).
    pub(super) pane_select: TextSelect,
    pub(super) look_select: TextSelect,
    /// A drag of one of the Quick Look card's edges, which sizes it.
    pub(super) look_drag: Option<super::quick_look::LookDrag>,
    /// The last press in Quick Look was on its card: letting go on the veil doesn't close it.
    pub(super) look_card_press: bool,
    /// The size of everything in the folder on screen, worked out in the background.
    pub(super) folder_total: super::folder_total::FolderTotal,
    /// The picture shown before the item now loading: Quick Look keeps drawing it while the next
    /// one loads, rather than a blank stage between them (#1184). Until anything else is shown.
    pub(super) leaving: Option<Preview>,
}

impl Previewer {
    pub(super) fn new() -> Self {
        Self {
            generation: 0,
            task: None,
            unpacking: Arc::default(),
            unpacked: None,
            zoom: Zoom::default(),
            pdf_cache: PdfCache,
            media: None,
            program: None,
            video: None,
            sound: super::video::Sound::default(),
            sound_save: None,
            full: super::video::FullScreen::default(),
            frame_h: Rc::default(),
            split: Rc::default(),
            info_scroll: Default::default(),
            scroll: gpui::ScrollHandle::new(),
            scrollbar: ScrollbarDrag::default(),
            hscrollbar: ScrollbarDrag::default(),
            look_scroll: gpui::ScrollHandle::new(),
            look_scrollbar: ScrollbarDrag::default(),
            look_hscrollbar: ScrollbarDrag::default(),
            pane_select: TextSelect::default(),
            look_select: TextSelect::default(),
            look_drag: None,
            look_card_press: false,
            folder_total: super::folder_total::FolderTotal::default(),
            leaving: None,
        }
    }

    /// Starts a new generation, so results of the reads before it are dropped, and returns it.
    /// The folder size being worked out for the item before stops.
    pub(super) fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.stop_folder_total();
        self.stop_unpacking();
        self.generation
    }

    /// The file being unpacked for a preview isn't wanted any more.
    pub(super) fn stop_unpacking(&mut self) {
        self.unpacked = None;
        std::mem::take(&mut self.unpacking).request_cancel();
    }

    /// Drops the read in flight, and its result should it arrive anyway.
    pub(super) fn drop_read(&mut self) {
        self.generation += 1;
        self.task = None;
        self.stop_folder_total();
        self.stop_unpacking();
    }

    /// The boundary under the pane's frame is being dragged.
    #[cfg(test)]
    pub(super) fn dragging(&self) -> bool {
        self.split.get().held
    }
}

impl Drop for Previewer {
    /// The tab is closed: nobody sees what is being unpacked for it.
    fn drop(&mut self) {
        self.unpacking.request_cancel();
    }
}

/// Preview pane frame ratio: pane width minus 32 padding, to height
pub(super) const PANE_IMAGE_RATIO: f32 = 268. / 200.;

/// Where the side preview was drawn at the last layout, and the drag of the boundary between its
/// content frame and its details. Measured while drawing and read by the drag, which works from
/// the cursor's position, so it is a `Cell` shared with the drawing callbacks.
#[derive(Clone, Copy, Default)]
pub(super) struct PaneSplit {
    /// Window y of the frame's top edge.
    pub(super) top: Pixels,
    /// Height of the whole pane column, padding included.
    pub(super) column: Pixels,
    /// How far below the frame's bottom edge the press landed, so the edge doesn't jump to the
    /// cursor.
    pub(super) grab: Pixels,
    /// Dragged or reset but not saved yet (saved when the mouse is released).
    pub(super) unsaved: bool,
    /// Pressed on the boundary and not released yet: a drag is under way.
    pub(super) held: bool,
}
/// Pane frame for PDFs: height to width, a little squatter than A4 so details still fit
pub(super) const PDF_FRAME_RATIO: f32 = 1.3;
/// The least height the side preview's frame keeps when the window is short (it gives up the rest
/// so the name and details stay on screen).
pub(super) fn pane_frame_min_h() -> gpui::Pixels {
    crate::theme::scaled_px(96.)
}
/// The tallest frame the layout gives: `screen_h` with the details folded away (the frame takes
/// the column), else the height the user dragged the boundary to, else the `auto` one. Never less
/// than the least height: a window tool can roll the window up to its title bar, and a part of
/// that is less (#1625).
pub(super) fn frame_cap_h(
    auto: gpui::Pixels,
    screen_h: gpui::Pixels,
    info_hidden: bool,
    dragged: Option<gpui::Pixels>,
) -> gpui::Pixels {
    let cap = if info_hidden {
        screen_h
    } else {
        dragged.unwrap_or(auto)
    };
    cap.max(pane_frame_min_h())
}
/// The frame height for a picture of `content` pixels (`None`: not a picture): `frame_h`, or less
/// when the picture drawn `drawn_w` wide is shorter, but never below the smallest frame.
pub(super) fn hugged_frame_h(
    frame_h: gpui::Pixels,
    drawn_w: gpui::Pixels,
    content: Option<(u32, u32)>,
) -> gpui::Pixels {
    match content {
        Some((w, h)) if w > 0 && h > 0 => {
            let fitted = drawn_w * (h as f32 / w as f32);
            frame_h.min(fitted).max(pane_frame_min_h().min(frame_h))
        }
        _ => frame_h,
    }
}

impl PreviewPane {
    /// Width of the pane's preview frame (the pane minus its padding).
    pub(super) fn pane_frame_w(&self) -> Pixels {
        (self.props.width - theme::s_16() * 2.).max(px(1.))
    }

    /// Height of the pane's frame for a PDF: page-shaped, but leaving room for the details below.
    pub(super) fn pdf_frame_h(&self, width: Pixels) -> Pixels {
        (width * PDF_FRAME_RATIO).min(self.props.screen.0.height * 0.55)
    }

    /// The tallest the frame gets for a PDF at `width`, as the layout will give it: the dragged
    /// height, the whole window with the details folded away, or the automatic one. The page is
    /// rendered for this box, so a taller frame never stretches a smaller picture (#1397).
    pub(super) fn pdf_frame_cap_h(&self, width: Pixels) -> Pixels {
        frame_cap_h(
            self.pdf_frame_h(width),
            self.props.screen.0.height,
            crate::prefs::preview_info_hidden(),
            self.dragged_frame_h(),
        )
    }

    /// Pixel size of what the body draws as one picture (images, SVG, video thumbnails, a
    /// single-page PDF); `None` for everything else, which fills its frame.
    pub(super) const fn content_size(body: &PreviewBody) -> Option<(u32, u32)> {
        match body {
            PreviewBody::Image { width, height, .. } => Some((*width, *height)),
            PreviewBody::Pdf(view) if view.render.pages <= 1 => {
                Some((view.render.width, view.render.height))
            }
            _ => None,
        }
    }

    /// Height of the pane's frame for images and text: the image ratio, but in a pane dragged
    /// wide it stops growing so the name and details stay on screen.
    pub(super) fn image_frame_h(&self, width: Pixels) -> Pixels {
        (width / PANE_IMAGE_RATIO).min(self.props.screen.0.height * 0.45)
    }

    /// The PDF page on screen, centered in `area` (logical pixels): with a hairline edge in the
    /// pane, `raised` like a sheet on Quick Look's stage.
    pub(super) fn pdf_page_view(
        render: &PdfPage,
        area: gpui::Size<Pixels>,
        raised: bool,
    ) -> AnyElement {
        let fit = fit_rect(
            Bounds::new(Point::default(), area),
            render.width,
            render.height,
        );
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(fit.size.width)
                    .h(fit.size.height)
                    .flex_none()
                    .rounded(theme::r_4())
                    .overflow_hidden()
                    .when(raised, |d| d.shadow(theme::elev_float()))
                    .when(!raised, |d| d.border_1().border_color(theme::line()))
                    .child(
                        img(Arc::clone(&render.image))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .into_any_element()
    }

    // ───────────────────────── Rendering ─────────────────────────

    /// Under the preview, like File Explorer's details pane: the kind's icon and the name on the
    /// left, the item's actions as icon buttons on the right. The row wraps: when the name and the
    /// actions don't fit side by side (a narrow pane, a long name), the actions move to a line of
    /// their own and the name gets the whole width, wrapping instead of being cut.
    pub(super) fn pane_title(&self, preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        // A shortcut or link has no icon of Arke's that says what it opens: its own, as in the list.
        let own = &self.props.icon;
        let leads = known_kind(&preview.path, &preview.entry) == FileKind::Shortcut
            || crate::media::is_file_link(&preview.entry);
        let icon = own
            .image
            .as_ref()
            .filter(|_| own.path.as_deref() == Some(preview.path.as_path()))
            .filter(|_| leads)
            .map_or_else(
                || preview_icon(preview, theme::icon_lg()),
                |image| {
                    img(Arc::clone(image))
                        .debug_selector(|| "pane-own-icon".to_owned())
                        .size(theme::icon_lg())
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                },
            );
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(theme::s_12())
            .gap_y(theme::s_6())
            .child(
                // Grows from the name's own width (not `flex_1`'s zero basis), so a name too wide
                // to sit next to the actions pushes them to the next line.
                div()
                    .flex_grow_1()
                    .flex_shrink_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(theme::s_12())
                    .child(div().flex_none().child(icon))
                    .child(
                        div()
                            .debug_selector(|| "pane-name".into())
                            .min_w_0()
                            .font_weight(theme::FW_STRONG)
                            .text_size(theme::fs_15())
                            .child(SharedString::from(
                                arke_core::tree::leaf(&preview.entry.name).to_owned(),
                            )),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "pane-actions".into())
                    .ml_auto()
                    .child(Self::pane_actions(preview, cx)),
            )
            .into_any_element()
    }

    /// Open, Open with, Copy path, Properties: what the context menu offers most for one item. Quiet
    /// on purpose (small, with a light hover), so the preview stays the thing to look at.
    pub(super) fn pane_actions(preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        let is_dir = preview.entry.is_dir_like();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_2())
            .child(quiet_button(
                "pane-open",
                crate::assets::Icon::External,
                true,
                t!("menu.open"),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(p) = this.preview.as_ref() {
                        cx.emit(PreviewEvent::Open {
                            path: p.path.clone(),
                            is_dir: p.entry.is_dir_like(),
                            close_look: false,
                        });
                    }
                }),
            ))
            .when(!is_dir, |d| {
                d.child(quiet_button(
                    "pane-open-with",
                    crate::assets::Icon::OpenWith,
                    true,
                    t!("menu.choose_app"),
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                            cx.emit(PreviewEvent::OpenWith(path));
                        }
                    }),
                ))
            })
            .child(quiet_button(
                "pane-copy-path",
                crate::assets::Icon::CopyPath,
                true,
                t!("menu.copy_path"),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(p) = this.preview.as_ref() {
                        cx.emit(PreviewEvent::CopyPath {
                            path: p.path.clone(),
                            is_dir: p.entry.is_dir_like(),
                        });
                    }
                }),
            ))
            .child(quiet_button(
                "pane-properties",
                crate::assets::Icon::Info,
                true,
                t!("menu.properties"),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(p) = this.preview.as_ref() {
                        cx.emit(PreviewEvent::Properties {
                            path: p.path.clone(),
                            is_dir: p.entry.is_dir_like(),
                        });
                    }
                }),
            ))
            .into_any_element()
    }

    /// The details as a titled list: label on the left, value on the right, grouped by spacing
    /// rather than lines. Values wrap instead of being cut, so a narrow pane still shows all of
    /// them. `raised`: drawn on Quick Look's card, which needs the stronger subtle text.
    pub(super) fn pane_info(
        &self,
        preview: &Preview,
        raised: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let location = t!("col.location").into_owned();
        let dates = [
            (t!("col.created").into_owned(), preview.entry.created),
            (t!("col.modified").into_owned(), preview.entry.modified),
        ];
        let subtle = if raised {
            theme::text_subtle_raised()
        } else {
            theme::text_subtle()
        };
        // In search results the item's folder isn't the one on screen: its location goes there.
        let reveal = self.props.search_mode;
        // A folder's size not worked out: its row's value is a link that works it out (#991).
        let size = (self.folder_total() == Some(Total::Ask)).then(|| t!("col.size").into_owned());
        // Each row with its date as it is drawn, which the list may write shorter.
        let rows: Vec<_> = self
            .preview_details(preview, cx)
            .into_iter()
            .map(|(key, value)| {
                let date = dates
                    .iter()
                    .find(|(label, _)| *label == key)
                    .and_then(|(_, time)| *time)
                    // Once: the list's short form, or the full one with "full dates".
                    .map(|time| self.date_text(Some(time), crate::prefs::full_dates()));
                (key, value, date)
            })
            .collect();
        let calculating = SharedString::from(t!("props.calculating"));
        let (label_w, stacked) = self.detail_columns(&rows, &location, &calculating, window);
        let column = (!stacked).then_some(label_w);
        let mut list = div()
            .flex()
            .flex_col()
            .text_size(theme::fs_12())
            .gap(if stacked { theme::s_8() } else { theme::s_6() });
        for (ix, (key, value, date)) in rows.into_iter().enumerate() {
            // A screen reader reads each row as one line, label and value.
            let spoken = crate::a11y::active().then(|| format!("{key}: {value}"));
            let link = reveal && key == location;
            let calculate = size.as_ref() == Some(&key);
            // A path wraps at its separators, so all of it shows.
            let shown = match date {
                Some(date) => date,
                None if key == location => wrappable_path(&value).into(),
                None => value.into(),
            };
            let value = div()
                .debug_selector(move || format!("pane-info-value-{ix}"))
                .min_w_0()
                .text_color(theme::text_muted())
                // On one line, as the size that takes its place.
                .when(shown == calculating, Styled::truncate)
                .child(shown);
            let value = if link {
                value
                    .id("pane-location")
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme::text()).underline())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                        if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                            let _ = this.events_tx.send(AppEvent::RevealPath(path));
                        }
                    }))
                    .tooltip(crate::workspace::tooltip(t!("menu.open_file_location")))
                    .into_any_element()
            } else if calculate {
                Self::calculate_link(value, cx).into_any_element()
            } else {
                value.into_any_element()
            };
            list = list.child(Self::detail_row(ix, key, value, spoken, column, subtle));
        }
        list.into_any_element()
    }

    /// One row of the Info list: the value beside a label column `column` wide, so the eye
    /// doesn't cross the pane to pair them; without the room (`None`), under its label.
    fn detail_row(
        ix: usize,
        key: String,
        value: AnyElement,
        spoken: Option<String>,
        column: Option<Pixels>,
        subtle: gpui::Rgba,
    ) -> impl IntoElement {
        let label = div()
            .debug_selector(move || format!("pane-info-label-{ix}"))
            .when_some(column, |d, width| d.w(width).flex_none())
            .flex()
            .items_center()
            .gap(theme::s_6())
            .text_color(subtle)
            .children(detail_icon(&key).map(|icon| {
                gpui::svg()
                    .path(icon.path())
                    .size(crate::theme::scaled_px(14.))
                    .flex_none()
                    .text_color(subtle)
            }))
            // Wraps where even the whole pane is too narrow for it.
            .child(div().flex_1().min_w_0().child(key));
        div()
            .id(("pane-info-row", ix))
            .when_some(spoken, |d, spoken| d.a11y_text(move || spoken))
            .flex()
            .map(|d| {
                if column.is_some() {
                    d.items_start().gap(theme::s_12())
                } else {
                    d.flex_col().gap(theme::s_2())
                }
            })
            .child(label)
            .child(
                div()
                    .when(column.is_some(), Styled::flex_1)
                    .min_w_0()
                    .child(value),
            )
    }

    /// How wide the Info list's labels are, and whether they go above their values: they do when
    /// the pane has no room beside them for the widest piece of a value that can't wrap, a word
    /// or a path's folder name. `rows`: label, value, and the date drawn instead of the value.
    /// A value that says `calculating` is only there until a folder's size is known: the list
    /// doesn't change its shape for it.
    fn detail_columns(
        &self,
        rows: &[(String, String, Option<SharedString>)],
        location: &str,
        calculating: &str,
        window: &Window,
    ) -> (Pixels, bool) {
        let width = |text: &str| {
            super::super::details::text_width(
                window,
                text,
                theme::fs_12(),
                gpui::FontWeight::NORMAL,
            )
        };
        let label_w = detail_label_w(rows.iter().map(|(key, _, _)| key.as_str()), width);
        let widest = rows
            .iter()
            .filter(|(_, value, _)| value != calculating)
            .flat_map(|(key, value, date)| {
                let text = date.as_ref().map_or(value.as_str(), AsRef::as_ref);
                let path = key == location;
                text.split(move |c: char| {
                    if path {
                        c == '\\'
                    } else {
                        // East Asian text wraps between any two characters.
                        c.is_whitespace() || c >= '\u{2e80}'
                    }
                })
            })
            .map(width)
            .max()
            .unwrap_or_default();
        let border = px(if self.props.bordered { 1. } else { 0. });
        // The pane's box without its padding and border (`preview_frame`).
        let room = self.props.width - theme::s_16() * 2. - border;
        (label_w, label_w + theme::s_12() + widest > room)
    }

    /// "Calculate" in the size row (#991): works out the folder's size on a click. Underlined at
    /// rest too, or among plain values it would read as one.
    fn calculate_link(value: gpui::Div, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        value
            .id("pane-calculate-size")
            .debug_selector(|| "pane-calculate-size".to_owned())
            .a11y(gpui::Role::Button, t!("sel.calculate"))
            .cursor_pointer()
            .underline()
            .hover(|s| s.text_color(theme::text()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.ask_folder_total(cx)))
    }

    /// The size row's value: a file's size, or everything inside a folder, worked out for this
    /// one folder in the background; "Calculating…" meanwhile, also while the contents are still
    /// being read, so the details don't move when they come in (#290). "Calculate" when it waits
    /// to be asked for (`folder_total.rs`). `None`: no row.
    fn size_row(&self, preview: &Preview) -> Option<String> {
        if !preview.entry.is_dir_like() {
            return Some(format_size(preview.entry.size));
        }
        match self.folder_total() {
            Some(Total::Known(bytes)) => Some(format_size(bytes)),
            // A link: worked out on a click (#991, see `pane_info`).
            Some(Total::Ask) => Some(t!("sel.calculate").into_owned()),
            None if self.totals_on_request() && matches!(preview.body, PreviewBody::Loading(_)) => {
                Some(t!("sel.calculate").into_owned())
            }
            Some(Total::Calculating) | None
                if matches!(
                    preview.body,
                    PreviewBody::Loading(_) | PreviewBody::Folder { .. }
                ) =>
            {
                Some(t!("props.calculating").into_owned())
            }
            Some(Total::Unknown | Total::Calculating) | None => None,
        }
    }

    pub(super) fn preview_details(
        &self,
        preview: &Preview,
        cx: &gpui::App,
    ) -> Vec<(String, String)> {
        let shell = &self.services.shell;
        let mut rows = vec![(t!("col.type").to_string(), type_label(&preview.entry))];
        if let Some(tags) = crate::explorer::Explorer::tag_words(&preview.path, cx) {
            rows.push((t!("tag.list").into_owned(), tags));
        }
        if let Some(size) = self.size_row(preview) {
            rows.push((t!("col.size").to_string(), size));
        }
        if let PreviewBody::Image {
            width,
            height,
            info,
            ..
        } = &preview.body
            && shows_pixel_size(&preview.path, &preview.entry)
        {
            rows.push((
                t!("preview.dimensions").to_string(),
                format!("{width} × {height}"),
            ));
            if let Some(info) = info {
                for (key, value) in [
                    ("preview.taken", &info.taken),
                    ("preview.camera", &info.camera),
                    ("preview.lens", &info.lens),
                    ("preview.exposure", &info.exposure),
                ] {
                    if let Some(value) = value {
                        rows.push((t!(key).into_owned(), value.clone()));
                    }
                }
            }
        }
        rows.extend(self.media_shown().map(media_rows).into_iter().flatten());
        if let Some(program) = self.program_shown() {
            rows.extend(
                program_rows(program).map(|(key, value)| (t!(key).into_owned(), value.to_owned())),
            );
        }
        if let PreviewBody::Gzip(inner)
        | PreviewBody::Text {
            inner: Some(inner), ..
        } = &preview.body
        {
            rows.push((t!("preview.gzip_name").to_string(), inner.name.clone()));
            if let Some(size) = inner.size {
                rows.push((t!("preview.gzip_size").to_string(), format_size(size)));
            }
        }
        if let PreviewBody::Text { encoding, .. } = &preview.body {
            rows.push((
                t!("preview.encoding").to_string(),
                match encoding {
                    TextEncoding::Legacy => t!("preview.encoding_legacy").into_owned(),
                    other => other.label().to_owned(),
                },
            ));
        }
        if let Some(t) = preview.entry.created {
            rows.push((t!("col.created").to_string(), shell.format_time_long(t)));
        }
        if let Some(t) = preview.entry.modified {
            rows.push((t!("col.modified").to_string(), shell.format_time_long(t)));
        }
        if let PreviewBody::Pdf(view) = &preview.body {
            rows.push((
                t!("preview.pages").to_string(),
                arke_core::format::format_count(view.render.pages as usize),
            ));
        }
        rows.extend(super::office::details(&preview.body));
        rows.push((
            t!("col.location").to_string(),
            arke_core::path::folder_of(&preview.path)
                .map_or_default(|folder| arke_core::path::shown_text(&folder)),
        ));
        rows
    }

    /// Scrollable content (text, Markdown, folders, archives) gets a scrollbar overlay.
    pub(super) const fn scrolls(body: &PreviewBody) -> bool {
        matches!(
            body,
            PreviewBody::Text { .. }
                | PreviewBody::Markdown(..)
                | PreviewBody::Archive(_)
                | PreviewBody::Folder { .. }
                | PreviewBody::Document(_)
        )
    }

    /// Text that can be selected and copied (#273): text and code, Markdown, Word documents and
    /// slides' text. (A sheet's cells are a grid, not running text.)
    pub(super) const fn has_text(body: &PreviewBody) -> bool {
        matches!(
            body,
            PreviewBody::Text { .. }
                | PreviewBody::Markdown(..)
                | PreviewBody::Document(_)
                | PreviewBody::Slides(_)
        )
    }

    /// Text that is a table (CSV, TSV): lines stay whole and the preview scrolls sideways instead
    /// of wrapping, so the columns stay lined up.
    pub(super) fn is_table_text(preview: &Preview) -> bool {
        matches!(preview.body, PreviewBody::Text { .. })
            && std::path::Path::new(preview.entry.name.as_ref())
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("csv") || e.eq_ignore_ascii_case("tsv"))
    }

    /// Stack scrollable content with its scrollbar on the right.
    pub(super) fn with_preview_scrollbar(
        body: AnyElement,
        scroll: &gpui::ScrollHandle,
        drag: &crate::scrollbar::ScrollbarDrag,
    ) -> AnyElement {
        Self::with_preview_scrollbars(body, scroll, drag, None)
    }

    /// [`Self::with_preview_scrollbar`], plus a sideways bar along the bottom for content that can
    /// be wider than its frame.
    pub(super) fn with_preview_scrollbars(
        body: AnyElement,
        scroll: &gpui::ScrollHandle,
        drag: &crate::scrollbar::ScrollbarDrag,
        hdrag: Option<&crate::scrollbar::ScrollbarDrag>,
    ) -> AnyElement {
        div()
            .relative()
            .size_full()
            .child(body)
            .child(crate::scrollbar::scrollbar(scroll.clone(), Rc::clone(drag)))
            .when_some(hdrag, |d, hdrag| {
                d.child(crate::scrollbar::hscrollbar(
                    scroll.clone(),
                    Rc::clone(hdrag),
                ))
            })
            .into_any_element()
    }

    /// For an item with nothing to preview, the icon the list draws for it (#1138), once the
    /// pane handed it over ([`PreviewProps::icon`]): a program's own icon, Windows' icon for its
    /// type, or Arke's with the default app's in its corner. `None` to draw the plain body.
    fn own_icon(&self, preview: &Preview) -> Option<AnyElement> {
        let icon = &self.props.icon;
        if !matches!(preview.body, PreviewBody::Nothing)
            || icon.path.as_deref() != Some(preview.path.as_path())
        {
            return None;
        }
        let visual = match (&icon.image, &icon.badge) {
            (Some(image), _) => img(Arc::clone(image))
                .size(preview_icon_size())
                .max_w_full()
                .max_h_full()
                .flex_none()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            (None, Some(badge)) => super::super::view::cells::with_app_badge(
                preview_icon(preview, nothing_icon_size()),
                Some(Arc::clone(badge)),
                nothing_icon_size(),
            ),
            (None, None) => return None,
        };
        Some(
            div()
                .debug_selector(|| "preview-own-icon".to_owned())
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(visual)
                .into_any_element(),
        )
    }

    /// `frame`: the size of the frame the body is drawn in, and the window's scale factor. Text is
    /// selectable on `select`'s surface.
    pub(super) fn preview_body(
        preview: &Preview,
        scroll: &gpui::ScrollHandle,
        bars: super::office::SheetBars,
        (frame, scale): (gpui::Size<Pixels>, f32),
        select: &TextSelect,
    ) -> AnyElement {
        match &preview.body {
            PreviewBody::Image {
                image,
                width,
                height,
                ..
            } => picture_body(image, (*width, *height), frame, scale),
            PreviewBody::Pdf(view) => img(Arc::clone(&view.render.image))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            PreviewBody::Text { doc, .. } => {
                super::text::code_view(doc, None, !Self::is_table_text(preview), scroll, select)
            }
            PreviewBody::Archive(listing) => Self::archive_list(listing, scroll),
            PreviewBody::Gzip(inner) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_8())
                .px(theme::s_12())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(preview_icon(preview, crate::theme::scaled_px(64.)))
                .child(div().text_center().child(gzip_summary(inner)))
                .into_any_element(),
            PreviewBody::Markdown(text, images) => div()
                .id("preview-markdown")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .p(theme::s_12())
                .map(theme::preview_sheet)
                .child(super::super::markdown_view::markdown(
                    text, images, false, select,
                ))
                .into_any_element(),
            PreviewBody::Folder { entries, total } => {
                Self::folder_list(&preview.path, entries, *total, scroll, None)
            }
            PreviewBody::Document(doc) => super::office::document_body(doc, false, scroll, select),
            PreviewBody::Workbook(view) => {
                super::office::sheet_grid(view, false, scroll, Some(bars))
            }
            PreviewBody::Slides(view) => super::office::slides_pane(view, select),
            PreviewBody::Loading(since) if media_loading(&preview.path, &preview.entry) => {
                media_placeholder(*since, &preview.path, &preview.entry)
            }
            PreviewBody::Loading(since) => loading_skeleton(*since),
            PreviewBody::Cloud => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_8())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(
                    gpui::svg()
                        .path(crate::assets::Icon::Cloud.path())
                        .size(crate::theme::scaled_px(32.))
                        .text_color(theme::text_subtle()),
                )
                .child(t!("preview.cloud").to_string())
                .into_any_element(),
            PreviewBody::Unreadable(reason) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_8())
                .px(theme::s_12())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(preview_icon(preview, crate::theme::scaled_px(32.)))
                .child(div().text_center().child(reason.clone()))
                .into_any_element(),
            // Drawn with its button by [`Self::locked_body`].
            PreviewBody::Locked => div().into_any_element(),
            PreviewBody::Nothing => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(preview_icon(preview, nothing_icon_size()))
                .into_any_element(),
        }
    }

    /// A file whose archive needs its password: a line that says so, and the button to give it.
    fn locked_body(cx: &Context<Self>) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_8())
            .px(theme::s_12())
            .text_center()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(
                gpui::svg()
                    .path(crate::assets::Icon::Lock.path())
                    .size(crate::theme::scaled_px(32.))
                    .text_color(theme::text_subtle()),
            )
            .child(t!("preview.locked").into_owned())
            .child(Self::password_button("preview-password", false, cx))
            .into_any_element()
    }

    /// "Enter password", for the archive the item on screen is in; `primary` in Quick Look.
    pub(super) fn password_button(
        id: &'static str,
        primary: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        use crate::components::{Button, ButtonSize, ButtonVariant};
        let button = Button::new(id, t!("archive_password.title").into_owned());
        let button = if primary {
            button
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Regular)
        } else {
            button
        };
        button
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(preview) = &this.preview {
                    cx.emit(PreviewEvent::GivePassword(preview.path.clone()));
                }
            }))
            .into_any_element()
    }

    /// The password was given: the file that waited for it is read again when the pane draws it.
    pub(in crate::explorer) fn unlocked(&mut self, cx: &mut Context<Self>) {
        let locked = |p: &Preview| matches!(p.body, PreviewBody::Locked);
        if self.preview.as_ref().is_some_and(locked) {
            self.clear(cx);
        }
    }

    /// Folder contents. With `cx` the entries are clickable: enter that folder and select the
    /// clicked item.
    pub(super) fn folder_list(
        dir: &Path,
        entries: &Arc<Vec<Entry>>,
        total: usize,
        scroll: &gpui::ScrollHandle,
        cx: Option<&mut Context<Self>>,
    ) -> AnyElement {
        Self::folder_list_at(dir, entries, total, None, scroll, cx)
    }

    /// [`folder_list`](Self::folder_list); `zoom` is Quick Look's text scale (`None` in the
    /// pane, which keeps the text size around it).
    pub(super) fn folder_list_at(
        dir: &Path,
        entries: &Arc<Vec<Entry>>,
        total: usize,
        zoom: Option<f32>,
        scroll: &gpui::ScrollHandle,
        mut cx: Option<&mut Context<Self>>,
    ) -> AnyElement {
        let scale = zoom.unwrap_or(1.);
        if entries.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("list.empty").into_owned())
                .into_any_element();
        }
        let rows: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let row = div()
                    .id(("preview-row", ix))
                    .debug_selector(|| format!("preview-row-{ix}"))
                    .h((theme::s_24() + theme::s_4()) * scale)
                    .px(theme::s_8())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(entry.dimmed(), |d| d.text_color(theme::text_subtle()))
                    .child(entry_icon(entry, theme::icon() * scale))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(Arc::clone(&entry.name))),
                    );
                match cx.as_deref_mut() {
                    Some(cx) => {
                        let dir = dir.to_path_buf();
                        let name = Arc::clone(&entry.name);
                        row.cursor_pointer()
                            .hover(|s| s.bg(theme::wash()))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(PreviewEvent::EnterSelecting {
                                    dir: dir.clone(),
                                    name: Arc::clone(&name),
                                });
                            }))
                            .into_any_element()
                    }
                    None => row.into_any_element(),
                }
            })
            .collect();
        let more = total.saturating_sub(entries.len());
        div()
            .id("preview-folder")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .when_some(zoom, |d, zoom| d.text_size(theme::fs_14() * zoom))
            .children(rows)
            .when(more > 0, |d| {
                d.child(
                    div()
                        .px(theme::s_8() * scale)
                        .py(theme::s_4() * scale)
                        .text_size(theme::fs_12() * scale)
                        .text_color(theme::text_subtle())
                        .child(
                            t!(
                                "preview.more_items",
                                count = arke_core::format::format_count(more)
                            )
                            .into_owned(),
                        ),
                )
            })
            .into_any_element()
    }

    /// Archive contents: dimmed parent folder, name, size.
    pub(super) fn archive_list(
        listing: &ArchiveListing,
        scroll: &gpui::ScrollHandle,
    ) -> AnyElement {
        Self::archive_list_at(listing, None, scroll)
    }

    /// [`archive_list`](Self::archive_list); `zoom` is Quick Look's text scale (`None` in the
    /// pane, which keeps the text size around it).
    pub(super) fn archive_list_at(
        listing: &ArchiveListing,
        zoom: Option<f32>,
        scroll: &gpui::ScrollHandle,
    ) -> AnyElement {
        let scale = zoom.unwrap_or(1.);
        let rows: Vec<AnyElement> = listing
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                // Names are drawn on one line: a line feed in one would overlap the next row (#1955).
                let (dir, name) = match item.path.rsplit_once('/') {
                    Some((dir, name)) => (
                        Some(format!("{}/", arke_core::archive::one_line(dir))),
                        arke_core::archive::one_line(name).into_owned(),
                    ),
                    None => (None, arke_core::archive::one_line(&item.path).into_owned()),
                };
                let side = theme::icon() * scale;
                let icon = if item.is_dir {
                    kind_icon(FileKind::Folder, side)
                } else {
                    super::super::path_icon(Path::new(&name), side)
                };
                div()
                    .id(("archive-row", ix))
                    .h((theme::s_24() + theme::s_4()) * scale)
                    .px(theme::s_8())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .child(icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .children(dir.map(|d| {
                                div()
                                    .flex_shrink(1.)
                                    .min_w_0()
                                    .text_ellipsis_start()
                                    .overflow_hidden()
                                    .text_color(theme::text_subtle())
                                    .child(d)
                            }))
                            .child(div().flex_none().child(name)),
                    )
                    .when(!item.is_dir, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(theme::fs_12() * scale)
                                .text_color(theme::text_subtle())
                                .child(format_size(item.size)),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let shown = listing.items.len();
        let more = (listing.files + listing.dirs).saturating_sub(shown);
        div()
            .id("preview-archive")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .when_some(zoom, |d, zoom| d.text_size(theme::fs_14() * zoom))
            .children(rows)
            .when(more > 0 || !listing.complete, |d| {
                d.child(
                    div()
                        .px(theme::s_8() * scale)
                        .py(theme::s_4() * scale)
                        .text_size(theme::fs_12() * scale)
                        .text_color(theme::text_subtle())
                        .child(if listing.complete {
                            t!(
                                "preview.more_items",
                                count = arke_core::format::format_count(more)
                            )
                            .into_owned()
                        } else {
                            t!("preview.more_unknown").into_owned()
                        }),
                )
            })
            .into_any_element()
    }

    pub(super) fn details_grid(rows: Vec<(String, String)>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(theme::s_6())
            .children(rows.into_iter().map(|(k, v)| {
                div()
                    .flex()
                    .gap(theme::s_12())
                    .text_size(theme::fs_12())
                    .child(
                        div()
                            .w(crate::theme::width_for_text(64.))
                            .flex_none()
                            .text_color(theme::text_subtle())
                            .child(k),
                    )
                    .child(
                        // Keep the end of long paths (the levels nearest the file).
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .text_color(theme::text_muted())
                            .child(v),
                    )
            }))
    }

    /// The frame height from the share the user dragged the boundary to (`None`: automatic, or the
    /// column isn't measured yet).
    pub(super) fn dragged_frame_h(&self) -> Option<Pixels> {
        let share = crate::prefs::preview_split()?;
        let column = self.previewer.split.get().column;
        (column > px(0.)).then(|| (column * share).max(pane_frame_min_h()))
    }

    /// A strip along the bottom of the preview content: drag it to give the content more or less
    /// of the pane's height (kept as a share of it, app-wide), double click for the automatic
    /// height again.
    pub(super) fn preview_split_handle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Its own row between the frame and the title, taking no height: the negative margin
        // cancels the column's gap above it. It lies in the gap under the frame, so it never
        // covers the content's scrollbars at the frame's bottom edge.
        div()
            .h_0()
            .mt(-theme::s_12())
            .relative()
            .child(self.preview_split_strip(cx))
    }

    pub(super) fn preview_split_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hit = div().absolute().left_0().right_0().top_0().h(theme::s_12());
        let line = div().absolute().left_0().right_0().top_0().h(px(2.));
        Splitter::new("preview-split", gpui::CursorStyle::ResizeRow)
            .dragging(self.previewer.split.get().held)
            // Where the press landed relative to the frame's bottom edge: the drag then moves the
            // edge by as much as the cursor moved.
            .on_start(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                cx.emit(PreviewEvent::Pressed);
                let mut split = this.previewer.split.get();
                let bottom = split.top + this.previewer.frame_h.get().unwrap_or_default();
                split.grab = e.position.y - bottom;
                split.held = true;
                this.previewer.split.set(split);
            }))
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                cx.emit(PreviewEvent::Pressed);
                crate::prefs::set_preview_split(None, cx);
                let mut split = this.previewer.split.get();
                split.unsaved = true;
                this.previewer.split.set(split);
                this.save_preview_split(cx);
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.drag_preview_split(e.position.y, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                let mut split = this.previewer.split.get();
                if std::mem::take(&mut split.held) {
                    this.previewer.split.set(split);
                    this.save_preview_split(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }

    /// The boundary moved during a drag, to `y`: the frame's bottom edge follows the cursor, kept
    /// as a share of the pane's height within the limits in `prefs`.
    pub(super) fn drag_preview_split(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let mut split = self.previewer.split.get();
        if !split.held || split.column <= px(0.) {
            return;
        }
        let height = y - split.grab - split.top;
        crate::prefs::set_preview_split(Some(f32::from(height) / f32::from(split.column)), cx);
        split.unsaved = true;
        self.previewer.split.set(split);
        cx.notify();
    }

    /// After dragging the boundary (or resetting it): the window saves the share to settings
    /// (all windows).
    pub(super) fn save_preview_split(&mut self, cx: &mut Context<Self>) {
        let mut split = self.previewer.split.get();
        if !std::mem::take(&mut split.unsaved) {
            return;
        }
        self.previewer.split.set(split);
        cx.emit(PreviewEvent::SplitMoved);
        cx.notify();
    }

    /// What the side preview shows in `pane` (from [`preview_frame`]): the item, or a note that
    /// nothing is selected. A multiple selection's summary is the Explorer's.
    #[expect(
        clippy::too_many_lines,
        reason = "Layouts for each kind (no selection, archive, folder, other) are kept together for easy comparison"
    )]
    fn preview_column(
        &self,
        pane: gpui::Div,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The text drawn below is placed anew.
        self.previewer.pane_select.begin_frame();
        let Some(preview) = &self.preview else {
            return pane
                .items_center()
                .justify_center()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("preview.nothing_selected").to_string())
                .into_any_element();
        };
        // Folders and archives: name and summary, the contents filling the column, and the same
        // details as a file's below. Loading has the same layout, so nothing jumps or disappears
        // when the contents come in (#290).
        let contents = match &preview.body {
            PreviewBody::Archive(_) | PreviewBody::Folder { .. } => true,
            PreviewBody::Loading(_) => {
                preview.entry.is_dir_like() || archive_kind(&preview.entry.name).is_some()
            }
            _ => false,
        };
        if contents {
            let summary = match &preview.body {
                PreviewBody::Archive(listing) => archive_summary(listing),
                PreviewBody::Folder { total, .. } => tn!("info.items", *total).into_owned(),
                // Keeps the line, so the list doesn't move up and back.
                _ => "\u{a0}".to_owned(),
            };
            let (scroll, drag) = (
                self.previewer.scroll.clone(),
                Rc::clone(&self.previewer.scrollbar),
            );
            let list = match &preview.body {
                PreviewBody::Archive(listing) => Self::with_preview_scrollbar(
                    Self::archive_list(listing, &scroll),
                    &scroll,
                    &drag,
                ),
                PreviewBody::Folder { entries, total } => Self::with_preview_scrollbar(
                    Self::folder_list(&preview.path, entries, *total, &scroll, Some(cx)),
                    &scroll,
                    &drag,
                ),
                PreviewBody::Loading(since) => loading_skeleton(*since),
                _ => div().into_any_element(),
            };
            return pane
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(theme::s_8())
                        .child(
                            div()
                                .flex_none()
                                .child(preview_icon(preview, crate::theme::scaled_px(20.))),
                        )
                        .child(
                            // Wraps like a file's name, so a narrow pane shows all of it.
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(theme::FW_STRONG)
                                .text_size(theme::fs_15())
                                .child(SharedString::from(
                                    arke_core::tree::leaf(&preview.entry.name).to_owned(),
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(summary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(crate::theme::scaled_px(96.))
                        .child(list),
                )
                .child(self.pane_info_block(preview, window, cx))
                .into_any_element();
        }
        // The pane's width follows the window or the user's drag, so the frame keeps the image
        // ratio instead of a fixed height (a fixed 200 px let wide panes push the image over the
        // name).
        let frame_w = self.pane_frame_w();
        // PDFs get a page-shaped frame from the start, so the layout doesn't jump once it renders.
        let paged = known_kind(&preview.path, &preview.entry) == FileKind::Pdf
            || super::office::page_shaped(&preview.entry);
        let blank = matches!(preview.body, PreviewBody::Cloud | PreviewBody::Locked);
        let auto_h = if paged && !blank {
            self.pdf_frame_h(frame_w)
        } else {
            self.image_frame_h(frame_w)
        };
        // With the details folded away (#180) the frame takes all the height the column has, and
        // there is no boundary to drag.
        let info_hidden = crate::prefs::preview_info_hidden();
        // The height the user dragged the boundary to replaces the automatic one.
        let dragged = if info_hidden {
            None
        } else {
            self.dragged_frame_h()
        };
        let cap = frame_cap_h(auto_h, self.props.screen.0.height, info_hidden, dragged);
        // A picture with a known shape doesn't get a frame taller than it is at this width, so
        // the boundary handle sits right under it. Like `cap`, never less than the least height.
        let drawn_w = match &preview.body {
            PreviewBody::Image { width, height, .. } => {
                frame_w.min(actual_size(*width, *height, window.scale_factor()).width)
            }
            _ => frame_w,
        };
        let frame_h = if info_hidden {
            cap
        } else {
            hugged_frame_h(cap, drawn_w, Self::content_size(&preview.body))
        };
        // The frame takes up to `frame_h` and gives height back in a short window, so the name and
        // details below it stay on screen. PDF pages fit the height it got (measured at the last
        // layout; drawn once more when that changes).
        let shown = gpui::size(
            frame_w,
            self.previewer
                .frame_h
                .get()
                .map_or(frame_h, |h| h.clamp(pane_frame_min_h(), frame_h)),
        );
        let measured = std::rc::Rc::clone(&self.previewer.frame_h);
        let frame_split = Rc::clone(&self.previewer.split);
        let measure = gpui::canvas(
            move |bounds, _, _| {
                measured.set(Some(bounds.size.height));
                let mut split = frame_split.get();
                split.top = bounds.origin.y;
                frame_split.set(split);
            },
            move |bounds, (), window, _| {
                if bounds.size.height.clamp(pane_frame_min_h(), frame_h) != shown.height {
                    crate::redraw::after_this_frame(window);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        // The whole column's height, which the dragged share is of. It is known only after the
        // first layout and changes with the window: draw again when it differs from the one used.
        let used_column = self.previewer.split.get().column;
        let column_split = Rc::clone(&self.previewer.split);
        let share_set = crate::prefs::preview_split().is_some();
        let column_measure = gpui::canvas(
            move |bounds, _, _| {
                let mut split = column_split.get();
                split.column = bounds.size.height;
                column_split.set(split);
            },
            move |bounds, (), window, _| {
                if share_set && bounds.size.height != used_column {
                    crate::redraw::after_this_frame(window);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        pane.relative()
            .child(column_measure)
            .child(
                div()
                    .relative()
                    .min_h(pane_frame_min_h())
                    .overflow_hidden()
                    .debug_selector(|| "preview-frame".into())
                    .map(|d| {
                        if dragged.is_some() {
                            // The dragged height, giving way first when the window is too short.
                            d.h(frame_h).flex_shrink(1.)
                        } else {
                            d.flex_1().max_h(frame_h)
                        }
                    })
                    .child(measure)
                    .child({
                        if let PreviewBody::Pdf(view) = &preview.body {
                            if view.render.pages > 1 {
                                self.pane_pdf_pages(view, shown, cx)
                            } else {
                                Self::pdf_page_view(&view.render, shown, false)
                            }
                        } else if let PreviewBody::Slides(view) = &preview.body
                            && view.deck.slides.len() > 1
                        {
                            let list = super::office::slides_list(
                                view,
                                frame_w,
                                &self.previewer.scroll,
                                &self.previewer.pane_select,
                            );
                            Self::with_preview_scrollbar(
                                self.selectable(list, false, cx),
                                &self.previewer.scroll,
                                &self.previewer.scrollbar,
                            )
                        } else if let Some(icon) = self.own_icon(preview) {
                            icon
                        } else if matches!(preview.body, PreviewBody::Locked) {
                            Self::locked_body(cx)
                        } else {
                            let body = Self::preview_body(
                                preview,
                                &self.previewer.scroll,
                                (
                                    Rc::clone(&self.previewer.scrollbar),
                                    Rc::clone(&self.previewer.hscrollbar),
                                ),
                                (shown, window.scale_factor()),
                                &self.previewer.pane_select,
                            );
                            // A single slide with a thumbnail shows the picture.
                            let picture = matches!(
                                &preview.body,
                                PreviewBody::Slides(view) if view.has_thumb()
                            );
                            let body = if Self::has_text(&preview.body) && !picture {
                                self.selectable(body, false, cx)
                            } else {
                                body
                            };
                            if Self::scrolls(&preview.body) {
                                // A table reaches past the frame sideways: its own bar.
                                Self::with_preview_scrollbars(
                                    body,
                                    &self.previewer.scroll,
                                    &self.previewer.scrollbar,
                                    Self::is_table_text(preview)
                                        .then_some(&self.previewer.hscrollbar),
                                )
                            } else {
                                body
                            }
                        }
                    }),
            )
            .children((!info_hidden).then(|| self.preview_split_handle(cx)))
            .child(div().flex_none().child(self.pane_title(preview, cx)))
            .child(self.pane_info_block(preview, window, cx))
            .into_any_element()
    }

    /// The details under the preview, under their heading. Only in a window too short for the
    /// rest: they scroll. The heading's button folds them away, and the preview takes their room
    /// (#180); the choice is kept for every pane and window.
    pub(super) fn pane_info_block(
        &self,
        preview: &Preview,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hidden = crate::prefs::preview_info_hidden();
        div()
            .flex()
            .flex_col()
            .flex_shrink(1.)
            .min_h_0()
            .gap(theme::s_6())
            .child(Self::info_heading(hidden))
            .when(!hidden, |d| {
                d.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_shrink(1.)
                        .min_h_0()
                        .child(
                            div()
                                .id("pane-info-scroll")
                                .flex_initial()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.previewer.info_scroll.0)
                                .child(self.pane_info(preview, false, window, cx)),
                        )
                        .child(crate::scrollbar::scrollbar(
                            self.previewer.info_scroll.0.clone(),
                            Rc::clone(&self.previewer.info_scroll.1),
                        )),
                )
            })
            .into_any_element()
    }

    /// "Info" over the details, with the button that folds them away or brings them back. Screen
    /// readers read it as a button that expands the details; the command palette has the same
    /// switch ("Show or hide the preview's details").
    fn info_heading(hidden: bool) -> impl IntoElement {
        use crate::workspace::TooltipBelowExt as _;
        let label = SharedString::from(if hidden {
            t!("preview.show_info").into_owned()
        } else {
            t!("preview.hide_info").into_owned()
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(t!("preview.info").into_owned())
            .child(
                crate::components::IconButton::new(
                    "pane-info-toggle",
                    crate::assets::Icon::ChevronRight,
                    label.clone(),
                )
                .size(crate::components::IconButtonSize::Small)
                .quiet()
                .expanded(!hidden)
                // Down while the details show; up, toward where they come back, while folded.
                .turn(if hidden {
                    -std::f32::consts::FRAC_PI_2
                } else {
                    std::f32::consts::FRAC_PI_2
                })
                .on_click(|_, _, cx| toggle_info(cx))
                .into_div()
                .tooltip_below(label),
            )
    }
}

/// Folds the preview pane's details away, or brings them back (#180): the button over them and
/// the command. Kept in the settings, so every pane and window follows, and the next start too.
pub(in crate::explorer) fn toggle_info(cx: &mut gpui::App) {
    let hidden = !crate::prefs::preview_info_hidden();
    crate::prefs::set_preview_info_hidden(hidden, cx);
    crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|st| st.preview_info_hidden = hidden, cx);
    });
}

/// The side preview draws itself, so a read that lands redraws it and not the pane around it.
/// Its pane puts the entity where the preview goes (`Explorer::side_preview`) and draws a
/// multiple selection's summary there instead; Quick Look is the pane's floating layer
/// ([`PreviewPane::render_quick_look`]).
impl Render for PreviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        let frame = preview_frame(self.props.width).when(self.props.bordered, |frame| {
            frame.border_l_1().border_color(theme::line())
        });
        self.preview_column(frame, window, cx)
    }
}

/// The side preview's box, `width` wide.
pub(in crate::explorer) fn preview_frame(width: Pixels) -> gpui::Div {
    div()
        .w(width)
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .p(theme::s_16())
}

/// Width of the label column in the preview pane's Info list: the icon and the widest of
/// `labels` as `width` measures it, and never less than the column the short ones always had.
fn detail_label_w<'a>(
    labels: impl Iterator<Item = &'a str>,
    width: impl Fn(&str) -> Pixels,
) -> Pixels {
    let text = labels.map(width).max().unwrap_or_default();
    // The icon, the gap after it, and a pixel so rounding never wraps the widest label.
    (theme::scaled_px(14.) + theme::s_6() + text + px(1.)).max(theme::width_for_text(96.))
}

/// A path that may wrap after each separator: the line breaker doesn't break after a backslash by
/// itself, so a zero-width space after every one gives it the place to. Spaces inside names become
/// no-break spaces, so a name like "Project 2026" isn't split at its space.
pub(super) fn wrappable_path(path: &str) -> String {
    path.replace(' ', "\u{a0}").replace('\\', "\\\u{200b}")
}

/// A video's or audio file's own details (#574), as File Explorer has them.
fn media_rows(media: &arke_core::media_info::MediaDetails) -> Vec<(String, String)> {
    use arke_core::media_info::{format_bitrate, format_duration, format_frame_rate};
    let size = media.resolution().map(|(w, h)| format!("{w} × {h}"));
    [
        ("preview.dimensions", size),
        ("preview.duration", media.duration_ms.map(format_duration)),
        ("preview.bitrate", media.bitrate.map(format_bitrate)),
        (
            "preview.frame_rate",
            media.frame_rate.map(format_frame_rate),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((t!(key).into_owned(), value?)))
    .collect()
}

/// What a program says of itself, by the name (untranslated) of each detail: what it is, its
/// version and who made it.
pub(crate) fn program_rows(
    program: &crate::shell::ProgramVersion,
) -> impl Iterator<Item = (&'static str, &str)> {
    [
        ("preview.program", program.description.as_str()),
        ("preview.version", &program.version),
        ("preview.company", &program.company),
    ]
    .into_iter()
    .filter(|(_, value)| !value.is_empty())
}

/// The small icon in front of a detail in the preview pane's Info list, by the detail's (translated)
/// label.
pub(super) fn detail_icon(key: &str) -> Option<crate::assets::Icon> {
    use crate::assets::Icon;
    // One icon per row, so no two rows of one item look alike.
    let icons = [
        ("col.type", Icon::FileExt),
        ("tag.list", Icon::Tag),
        ("col.size", Icon::Drive),
        ("col.created", Icon::Calendar),
        ("col.modified", Icon::Clock),
        ("col.location", Icon::Folder),
        ("preview.dimensions", Icon::Dimensions),
        ("preview.duration", Icon::History),
        ("preview.bitrate", Icon::Bolt),
        ("preview.frame_rate", Icon::KfVideos),
        ("preview.program", Icon::Window),
        ("preview.version", Icon::Info),
        ("preview.company", Icon::KfUser),
        ("preview.taken", Icon::Image),
        ("preview.camera", Icon::Camera),
        ("preview.lens", Icon::Lens),
        ("preview.exposure", Icon::Sun),
        ("preview.encoding", Icon::Font),
        ("preview.gzip_name", Icon::FtArchive),
        ("preview.gzip_size", Icon::Zip),
        ("preview.pages", Icon::PageLine),
        ("preview.sheets", Icon::FtSheet),
        ("preview.slides", Icon::FtSlides),
    ];
    icons
        .into_iter()
        .find(|(label, _)| t!(*label) == key)
        .map(|(_, icon)| icon)
}

/// A small icon button for actions next to content (the preview pane's title row): a quiet
/// button whose icon lights up on a light wash under the mouse.
pub(super) fn quiet_button(
    id: &'static str,
    icon: crate::assets::Icon,
    enabled: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    use crate::workspace::TooltipBelowExt as _;
    let tip = SharedString::from(tip.to_string());
    crate::components::IconButton::new(id, icon, tip.clone())
        .size(crate::components::IconButtonSize::Medium)
        .quiet()
        .disabled(!enabled)
        .into_div()
        .when(enabled, |d| d.on_click(on_click))
        .tooltip_below(tip)
}

/// "12 files, 3 folders · 4.2 MB unpacked"
pub(super) fn archive_summary(listing: &ArchiveListing) -> String {
    let mut text = t!(
        "preview.archive_summary",
        files = tn!("preview.files_only", listing.files),
        dirs = tn!("preview.dirs_only", listing.dirs),
        size = format_size(listing.size)
    )
    .into_owned();
    if !listing.complete {
        text.push_str(&t!("preview.archive_partial"));
    }
    text
}

/// A picture of `width` by `height` pixels in a frame of size `frame`. Placed here as on Quick
/// Look's stage, a small picture at its own size (#2559); GPUI sizes by the image's own ratio and
/// portrait photos overflow.
fn picture_body(
    image: &Arc<gpui::RenderImage>,
    (width, height): (u32, u32),
    frame: gpui::Size<Pixels>,
    scale: f32,
) -> AnyElement {
    let area = Bounds::new(Point::default(), frame);
    let shown = shown_rect(area, width, height, scale);
    let fitted = shown == fit_rect(area, width, height);
    div()
        .relative()
        .size_full()
        .child(
            div()
                .debug_selector(|| "preview-picture".to_owned())
                .absolute()
                .left(shown.origin.x)
                .top(shown.origin.y)
                .w(shown.size.width)
                .h(shown.size.height)
                .child(
                    img(Arc::clone(image))
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                        // An icon would lose its corners.
                        .when(fitted, |picture| picture.rounded(theme::r_8())),
                ),
        )
        .into_any_element()
}

/// Loading: draw nothing for the first moment (most loads finish by then), then a few pulsing gray
/// bars. Quieter than a "Loading…" line. No pulse when system animations are off.
pub(super) fn loading_skeleton(since: std::time::Instant) -> AnyElement {
    const WIDTHS: [f32; 7] = [0.82, 0.64, 0.9, 0.55, 0.74, 0.6, 0.86];
    if since.elapsed() < LOADING_GRACE {
        return div().size_full().into_any_element();
    }
    let bars = div()
        .id("preview-skeleton")
        .size_full()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .p(theme::s_8())
        .children(WIDTHS.iter().map(|w| {
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    div()
                        .size(crate::theme::scaled_px(14.))
                        .flex_none()
                        .rounded(theme::r_4())
                        .bg(theme::wash_strong()),
                )
                .child(
                    div()
                        .h(crate::theme::scaled_px(10.))
                        .w(gpui::relative(*w))
                        .rounded(theme::r_4())
                        .bg(theme::wash_strong()),
                )
        }));
    pulsing(bars, "preview-skeleton-pulse")
}

/// The previewed file's type icon, by what its content was found to be where its name doesn't say.
pub(super) fn preview_icon(preview: &Preview, size: gpui::Pixels) -> AnyElement {
    typed_icon(
        known_kind(&preview.path, &preview.entry),
        preview.entry.extension(),
        size,
    )
}

/// Loading a picture or a video frame: draw nothing for the first moment, then a blank pulsing
/// frame that fills the media area, so the picture replaces it in place. A faint icon of the
/// kind sits in the middle. No text.
pub(super) fn media_placeholder(
    since: std::time::Instant,
    path: &std::path::Path,
    entry: &Entry,
) -> AnyElement {
    if since.elapsed() < LOADING_GRACE {
        return div().size_full().into_any_element();
    }
    let kind = match known_kind(path, entry) {
        FileKind::Video => FileKind::Video,
        FileKind::Image => FileKind::Image,
        _ => FileKind::Pdf,
    };
    let frame = div()
        .id("media-placeholder")
        .debug_selector(|| "media-placeholder".into())
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .bg(theme::wash())
        .child(
            div()
                .id("media-placeholder-icon")
                .debug_selector(|| "media-placeholder-icon".into())
                .opacity(0.45)
                .child(kind_icon(kind, crate::theme::scaled_px(40.))),
        );
    pulsing(frame, "media-placeholder-pulse")
}

/// `el` pulsing gently while something loads (still with animations off).
pub(in crate::explorer) fn pulsing<E>(el: E, id: impl Into<gpui::ElementId>) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if !crate::motion::enabled() {
        return el.into_any_element();
    }
    gpui::AnimationExt::with_animation(
        el,
        id,
        gpui::Animation::new(SKELETON_PULSE).repeat(),
        |d, t| {
            // Smooth 0 -> 1 -> 0 wave
            let pulse = (1. - (t * std::f32::consts::TAU).cos()) / 2.;
            d.opacity(0.45 + 0.55 * pulse)
        },
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use rust_i18n::t;

    use super::detail_icon;

    /// Every detail of the Info list has an icon of its own, the tags too.
    #[test]
    fn each_detail_has_its_own_icon() {
        let keys = [
            "col.type",
            "tag.list",
            "col.size",
            "col.created",
            "col.modified",
        ];
        let icons: Vec<_> = keys
            .iter()
            .map(|key| detail_icon(&t!(*key)).unwrap_or_else(|| panic!("{key} has no icon")))
            .collect();
        let mut distinct = icons.clone();
        distinct.sort_by_key(|icon| icon.path());
        distinct.dedup();
        assert_eq!(distinct.len(), icons.len(), "{icons:?}");
    }
}
