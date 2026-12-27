// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Quick Look's zoom: an image fits the stage until the wheel zooms it or a click shows it at
//! actual size; everything else zooms in steps with Ctrl+wheel or Ctrl+= and Ctrl+-.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Bounds, Context, Pixels, Point, RenderImage, Window, point, px};

use super::super::{AppEvent, spawn_thread};
use super::pane::PreviewPane;
use super::quick_look::{look_stage, pdf_pad, pdf_pad_bottom};
use super::{IMAGE_SIDE, PageTurn, Preview, PreviewBody};

/// Quick Look zoom: fit to window by default; the wheel zooms around the pointer, a click toggles
/// actual size (one image pixel per screen pixel), and a drag pans. Everything else (text,
/// documents, listings, PDF pages) zooms in steps with Ctrl+wheel, kept from item to item until
/// Quick Look closes.
pub(super) struct Zoom {
    /// Step in [`DOC_ZOOMS`] for everything but images
    pub(super) doc: usize,
    /// Wheel notches not yet turned into a document zoom step or a page turn (touchpads send
    /// fractions)
    pub(super) wheel: f32,
    pub(super) on: bool,
    /// Displayed size relative to actual size (1.0 = 100%) while `on`.
    pub(super) scale: f32,
    /// Full-resolution image (long side up to [`ZOOM_SIDE`]); until loaded, the preview image is
    /// scaled up
    pub(super) full: Option<Arc<RenderImage>>,
    pub(super) generation: u64,
    /// Image top-left relative to the image area's top-left
    pub(super) pan: Point<Pixels>,
    /// Press position and last position; releasing without much movement counts as a click
    pub(super) press: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Image area bounds, known after paint
    pub(super) view: Rc<Cell<Bounds<Pixels>>>,
    /// A zoomed-in SVG drawn again from its vectors.
    pub(super) svg: SvgZoom,
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            doc: DOC_ZOOM_NORMAL,
            wheel: 0.,
            on: false,
            scale: 0.,
            full: None,
            generation: 0,
            pan: Point::default(),
            press: None,
            view: Rc::default(),
            svg: SvgZoom::default(),
        }
    }
}

/// Whether `path` is an SVG drawing, by its extension.
fn is_svg_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| arke_core::filetype::is_svg_extension(&ext.to_ascii_lowercase()))
}

/// A part of a picture as fractions of the whole: left, top, right, bottom.
pub(super) type Part = [f32; 4];

/// What Quick Look has of an SVG zoomed in: the file parsed while this preview is shown, so a zoom
/// step doesn't read it again, and the part of it drawn sharp.
#[derive(Default)]
pub(super) struct SvgZoom {
    parsed: Option<Arc<gpui::ParsedSvg>>,
    pub(super) sharp: Option<SvgSharp>,
    /// A draw is running; the next is asked for when it is done, from what is shown by then, so the
    /// newest wish wins and only one runs at a time.
    running: bool,
    /// The file couldn't be drawn again: it is not asked again.
    failed: bool,
    /// The window's scale factor at the last ask, for the one asked for when a draw is done.
    window_scale: f32,
    /// What was drawn last: asking for the same again would give the same, also where it falls
    /// short of what is shown (a view wider than one drawing can be).
    asked: Option<SvgWish>,
}

/// A part of an SVG drawn at the size it is shown at (device pixels), kept on top of the picture
/// that stands in until it is there.
pub(crate) struct SvgSharp {
    pub(super) image: Arc<RenderImage>,
    /// The part of the picture it is, as fractions of the whole.
    pub(super) part: Part,
    /// Pixels of the whole picture's width it was drawn at.
    full_width: i32,
}

impl SvgSharp {
    /// Whether it is no coarser than `shown_width` device pixels for the whole picture and holds
    /// all of `visible`: zooming a little or panning inside it asks nothing more.
    fn serves(&self, visible: Part, shown_width: f32) -> bool {
        // A pixel's rounding either way is not a coarser picture.
        self.full_width as f32 + 1. >= shown_width && self.covers(visible)
    }

    /// Whether it holds all of `visible`.
    pub(super) fn covers(&self, visible: Part) -> bool {
        self.part[0] <= visible[0]
            && self.part[1] <= visible[1]
            && self.part[2] >= visible[2]
            && self.part[3] >= visible[3]
    }
}

/// What to draw of an SVG: a part of it, and the pixels per pixel of the preview's picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SvgWish {
    pub(super) part: Part,
    pub(super) scale: f32,
}

/// The part of the zoomed picture inside the image area, as fractions of it. `pan` is the
/// picture's top-left in the area, `content` its size and `view` the area's.
pub(super) fn visible_part(
    pan: Point<Pixels>,
    content: gpui::Size<Pixels>,
    view: gpui::Size<Pixels>,
) -> Part {
    let span = |p: Pixels, c: Pixels, v: Pixels| {
        if c <= px(0.) {
            return (0., 1.);
        }
        (
            ((px(0.) - p) / c).clamp(0., 1.),
            ((v - p) / c).clamp(0., 1.),
        )
    };
    let (left, right) = span(pan.x, content.width, view.width);
    let (top, bottom) = span(pan.y, content.height, view.height);
    [left, top, right, bottom]
}

/// What to draw of an SVG shown `shown` device pixels big (the whole picture) at zoom `zoom`, with
/// `visible` on screen: the visible part and a quarter of it more each way, so a short pan is
/// already drawn, a wheel notch finer than shown, so the next one is too, and nothing past
/// `limit` pixels on a side, the most the renderer draws. Not finer than shown when the part
/// would not fit otherwise.
pub(super) fn svg_wish(visible: Part, shown: (f32, f32), zoom: f32, limit: f32) -> SvgWish {
    // Less margin where the limit leaves no room for it: what is visible comes first.
    let grow = |low: f32, high: f32, shown: f32| {
        let room = (limit / shown.max(1.) - (high - low)) / 2.;
        let margin = ((high - low) / 4.).min(room).max(0.);
        ((low - margin).max(0.), (high + margin).min(1.))
    };
    let (left, right) = grow(visible[0], visible[2], shown.0);
    let (top, bottom) = grow(visible[1], visible[3], shown.1);
    let (width, height) = ((right - left) * shown.0, (bottom - top) * shown.1);
    let finer = ZOOM_STEP
        .min(limit / width.max(1.))
        .min(limit / height.max(1.))
        .max(1.);
    SvgWish {
        part: [left, top, right, bottom],
        scale: zoom * finer,
    }
}

/// Draws `wish` of `parsed`, a picture whose preview is `size` pixels: the pixels of the part at
/// the scale wished, no more than the renderer's limit on a side (the part that is drawn is in
/// the result).
pub(super) fn draw_sharp(
    renderer: &gpui::SvgRenderer,
    parsed: &gpui::ParsedSvg,
    size: (u32, u32),
    wish: SvgWish,
) -> Option<SvgSharp> {
    use gpui::DevicePixels;
    let limit = i32::try_from(gpui::MAX_SVG_SIDE).ok()?;
    let whole = |side: u32| ((side as f32 * wish.scale).round() as i32).max(1);
    let (full_width, full_height) = (whole(size.0), whole(size.1));
    // The pixels of the part on one axis: from the one holding its start to the one holding its
    // end, within the picture and the limit.
    let span = |low: f32, high: f32, full: i32| {
        let from = ((low * full as f32).floor() as i32).clamp(0, full - 1);
        let to = ((high * full as f32).ceil() as i32).clamp(from + 1, full);
        (from, (to - from).min(limit))
    };
    let (x, width) = span(wish.part[0], wish.part[2], full_width);
    let (y, height) = span(wish.part[1], wish.part[3], full_height);
    let image = renderer
        .render_parsed_part(
            parsed,
            gpui::size(DevicePixels(full_width), DevicePixels(full_height)),
            Bounds::new(
                point(DevicePixels(x), DevicePixels(y)),
                gpui::size(DevicePixels(width), DevicePixels(height)),
            ),
        )
        .ok()?;
    Some(SvgSharp {
        image,
        part: [
            x as f32 / full_width as f32,
            y as f32 / full_height as f32,
            (x + width) as f32 / full_width as f32,
            (y + height) as f32 / full_height as f32,
        ],
        full_width,
    })
}

/// Quick Look's document zoom steps (text size, or PDF page size relative to fitting the stage).
pub(super) const DOC_ZOOMS: [f32; 10] = [0.75, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3.];
pub(super) const DOC_ZOOM_NORMAL: usize = 2;
/// Longest side (device pixels) a zoomed PDF page is rendered at; past it the page is scaled up
/// (a full-screen page at 300 % would otherwise be a 100 MB bitmap).
pub(super) const PDF_ZOOM_SIDE: f32 = 4096.;

/// Long side of the high-res image for "actual size" (4096² × 4 ≈ 64 MB)
pub(super) const ZOOM_SIDE: u32 = 4096;
/// Zoom change per wheel notch
pub(super) const ZOOM_STEP: f32 = 1.2;
/// Largest zoom (relative to actual size)
pub(super) const ZOOM_MAX: f32 = 16.;
/// A touchpad pinch that reaches the window as Ctrl+wheel sends many small deltas, each a fraction
/// of a notch, which at the notch's own rate zoomed about 1 % in a whole gesture (#1921). Deltas
/// under a notch count this many times over; a notch and more keep [`ZOOM_STEP`].
const PRECISE_GAIN: f32 = 3.;

/// Zoom notches (positive = in) of a vertical wheel delta, `line` being one line of it: three lines
/// are one notch, the Windows default for a mouse wheel. Smaller (touchpad) deltas weigh more so
/// a pinch zooms at the pace of the fingers.
pub(super) fn wheel_notches(delta_y: Pixels, line: Pixels) -> f32 {
    let notches = delta_y / (line * 3.);
    if notches.abs() < 1. {
        notches * PRECISE_GAIN
    } else {
        notches
    }
}

/// Zoom notches of a touchpad pinch event that changed the scale by `delta` (0.2 is 20 %): the
/// size follows the fingers exactly, as [`ZOOM_STEP`] to the power of the notches.
pub(super) fn pinch_notches(delta: f32) -> f32 {
    (1. + delta).max(0.05).ln() / ZOOM_STEP.ln()
}

/// Fit-to-window rect of the image within the image area (centered, aspect kept).
pub(super) fn fit_rect(view: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    let aspect = width as f32 / height.max(1) as f32;
    let (vw, vh) = (view.size.width, view.size.height);
    let fw = vw.min(vh * aspect);
    let fh = fw / aspect;
    Bounds::new(
        point(
            view.origin.x + (vw - fw) / 2.,
            view.origin.y + (vh - fh) / 2.,
        ),
        gpui::size(fw, fh),
    )
}

/// Image size at 100% (logical pixels).
pub(super) fn actual_size(width: u32, height: u32, scale: f32) -> gpui::Size<Pixels> {
    gpui::size(px(width as f32 / scale), px(height as f32 / scale))
}

/// Where Quick Look draws the image when not zoomed: fitted to the area, but never enlarged past
/// its actual size (`scale` is the window's scale factor). A small image stays sharp at 1:1 in
/// the middle instead of being blown up into a blur; the wheel still zooms past that.
pub(super) fn shown_rect(
    view: Bounds<Pixels>,
    width: u32,
    height: u32,
    scale: f32,
) -> Bounds<Pixels> {
    let fit = fit_rect(view, width, height);
    let actual = actual_size(width, height, scale);
    if fit.size.width <= actual.width {
        return fit;
    }
    Bounds::new(
        point(
            view.origin.x + (view.size.width - actual.width) / 2.,
            view.origin.y + (view.size.height - actual.height) / 2.,
        ),
        actual,
    )
}

/// An image larger than the area can't be dragged past its edges; a smaller one stays centered.
pub(super) fn clamp_pan(
    pan: Point<Pixels>,
    content: gpui::Size<Pixels>,
    view: gpui::Size<Pixels>,
) -> Point<Pixels> {
    let axis = |p: Pixels, c: Pixels, v: Pixels| {
        if c > v {
            p.max(v - c).min(px(0.))
        } else {
            (v - c) / 2.
        }
    };
    point(
        axis(pan.x, content.width, view.width),
        axis(pan.y, content.height, view.height),
    )
}

impl PreviewPane {
    /// Back to fit-to-window, dropping the high-res image.
    pub(in crate::explorer) fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.previewer.zoom.full.take() {
            crate::media::drop_image_later(image, cx);
        }
        // The drawing and the parsed file go with the preview that had them.
        if let Some(sharp) = self.previewer.zoom.svg.sharp.take() {
            crate::media::drop_image_later(sharp.image, cx);
        }
        self.previewer.zoom.svg = SvgZoom::default();
        self.previewer.zoom.on = false;
        self.previewer.zoom.press = None;
        self.previewer.zoom.generation += 1;
    }

    /// A zoomed-in SVG drawn again at the size it is shown at, in the background, while the
    /// picture it has stays on screen. Nothing is asked while what is drawn is no coarser than what
    /// is shown and holds what is visible (a little zoom or pan), nor while a draw is running: the
    /// one that ends asks again from what is shown by then. Rasters, and an SVG shown at most as
    /// big as the preview's picture, have nothing to do here.
    fn sharpen_svg(&mut self, scale: f32, cx: &mut Context<Self>) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let zoom = &mut self.previewer.zoom;
        if !zoom.on || zoom.scale <= 1. || zoom.svg.failed || !is_svg_path(path) {
            return;
        }
        zoom.svg.window_scale = scale;
        if zoom.svg.running {
            return;
        }
        let (width, height) = (*width, *height);
        let content = self.zoomed_size(width, height, scale);
        let zoom = &self.previewer.zoom;
        let visible = visible_part(zoom.pan, content, zoom.view.get().size);
        let shown = (
            f32::from(content.width) * scale,
            f32::from(content.height) * scale,
        );
        if zoom
            .svg
            .sharp
            .as_ref()
            .is_some_and(|sharp| sharp.serves(visible, shown.0))
        {
            return;
        }
        let wish = svg_wish(visible, shown, zoom.scale, gpui::MAX_SVG_SIDE as f32);
        if zoom.svg.asked == Some(wish) {
            return;
        }
        self.previewer.zoom.svg.asked = Some(wish);
        self.draw_svg_again(wish, (width, height), cx);
    }

    fn draw_svg_again(&mut self, wish: SvgWish, size: (u32, u32), cx: &mut Context<Self>) {
        let Some(preview) = &self.preview else {
            return;
        };
        let (path, bytes) = (preview.path.clone(), preview.entry.size);
        let zoom = &mut self.previewer.zoom;
        zoom.svg.running = true;
        let generation = zoom.generation;
        let parsed = zoom.svg.parsed.clone();
        let renderer = cx.svg_renderer();
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        spawn_thread("zoom-svg", move || {
            // The first draw parses the file; the ones after it use what that kept.
            let parsed = parsed.or_else(|| {
                super::load::parse_svg_file(fs.as_ref(), &renderer, &path, bytes).map(Arc::new)
            });
            let sharp = parsed
                .as_ref()
                .and_then(|parsed| draw_sharp(&renderer, parsed, size, wish));
            let _ = tx.send(AppEvent::ZoomSvg {
                generation,
                parsed,
                sharp,
            });
        });
    }

    pub(in crate::explorer) fn handle_zoom_svg(
        &mut self,
        generation: u64,
        parsed: Option<Arc<gpui::ParsedSvg>>,
        sharp: Option<SvgSharp>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.previewer.zoom.generation {
            // Another item since: not this one's.
            if let Some(sharp) = sharp {
                crate::media::drop_image_later(sharp.image, cx);
            }
            return;
        }
        let svg = &mut self.previewer.zoom.svg;
        svg.running = false;
        svg.failed = sharp.is_none();
        if parsed.is_some() {
            svg.parsed = parsed;
        }
        if let Some(sharp) = sharp
            && let Some(old) = svg.sharp.replace(sharp)
        {
            crate::media::drop_image_later(old.image, cx);
        }
        cx.notify();
        // The wheel or a drag may have gone on while it was drawn.
        self.sharpen_svg(self.previewer.zoom.svg.window_scale, cx);
    }

    pub(in crate::explorer) fn handle_zoom_image(
        &mut self,
        generation: u64,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        match image {
            Some(image)
                if generation == self.previewer.zoom.generation && self.previewer.zoom.on =>
            {
                if let Some(old) = self.previewer.zoom.full.replace(image) {
                    crate::media::drop_image_later(old, cx);
                }
                cx.notify();
            }
            Some(image) => crate::media::drop_image_later(image, cx),
            None => {}
        }
    }

    /// Click toggles fit and actual size. When zooming in, the clicked point stays centered.
    pub(super) fn toggle_zoom(&mut self, at: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let (width, height, path) = (*width, *height, path.clone());
        if self.previewer.zoom.on {
            self.previewer.zoom.on = false;
            cx.notify();
            return;
        }
        let view = self.previewer.zoom.view.get();
        let fit = shown_rect(view, width, height, scale);
        let fx = ((at.x - fit.origin.x) / fit.size.width).clamp(0., 1.);
        let fy = ((at.y - fit.origin.y) / fit.size.height).clamp(0., 1.);
        let content = actual_size(width, height, scale);
        let pan = point(
            view.size.width / 2. - content.width * fx,
            view.size.height / 2. - content.height * fy,
        );
        self.previewer.zoom.pan = clamp_pan(pan, content, view.size);
        self.previewer.zoom.on = true;
        self.previewer.zoom.scale = 1.;
        self.load_full_image(path, width, height);
        cx.notify();
    }

    /// Wheel over the image: zoom in or out by `notches` (positive = in), keeping the image point
    /// under the pointer `at` in place. Zooming out past fit-to-window goes back to fit.
    pub(super) fn wheel_zoom(
        &mut self,
        at: Point<Pixels>,
        notches: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let (width, height, path) = (*width, *height, path.clone());
        let view = self.previewer.zoom.view.get();
        if view.size.width <= px(0.) || notches == 0. {
            return;
        }
        let actual = actual_size(width, height, scale);
        // Everything below is relative to the image area's top-left.
        let fit = shown_rect(
            Bounds::new(Point::default(), view.size),
            width,
            height,
            scale,
        );
        let fit_scale = fit.size.width / actual.width;
        let (current, pan) = if self.previewer.zoom.on {
            (self.previewer.zoom.scale, self.previewer.zoom.pan)
        } else {
            (fit_scale, fit.origin)
        };
        let next = (current * ZOOM_STEP.powf(notches)).min(ZOOM_MAX);
        if next <= fit_scale {
            self.previewer.zoom.on = false;
            cx.notify();
            return;
        }
        let pointer = at - view.origin;
        let shown = gpui::size(actual.width * current, actual.height * current);
        let fx = (pointer.x - pan.x) / shown.width;
        let fy = (pointer.y - pan.y) / shown.height;
        let content = gpui::size(actual.width * next, actual.height * next);
        let pan = point(
            pointer.x - content.width * fx,
            pointer.y - content.height * fy,
        );
        self.previewer.zoom.pan = clamp_pan(pan, content, view.size);
        self.previewer.zoom.scale = next;
        self.previewer.zoom.on = true;
        self.load_full_image(path, width, height);
        self.sharpen_svg(scale, cx);
        cx.notify();
    }

    /// The preview image is at most `IMAGE_SIDE` on the long side; when zoomed, load a sharp one
    /// in the background if the original is larger.
    pub(super) fn load_full_image(&mut self, path: PathBuf, width: u32, height: u32) {
        if self.previewer.zoom.full.is_none() && width.max(height) > IMAGE_SIDE {
            self.previewer.zoom.generation += 1;
            let generation = self.previewer.zoom.generation;
            let fs = Arc::clone(&self.services.fs);
            let shell = Arc::clone(&self.services.shell);
            let tx = self.events_tx.clone();
            spawn_thread("zoom-image", move || {
                let extension = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map_or_default(str::to_ascii_lowercase);
                // A picture only Windows can decode (JPEG XL: the one of these whose size is the
                // file's, so the only one that gets here) is asked for at the zoom's size.
                if arke_core::filetype::is_shell_image_extension(&extension) {
                    let picture = shell.video_thumbnail(&path, ZOOM_SIDE).ok().flatten();
                    let image = picture.and_then(crate::media::to_render_image);
                    let _ = tx.send(AppEvent::ZoomImage { generation, image });
                    return;
                }
                // A camera raw file shows the preview it carries (#333), as big as it is.
                let raw = arke_core::raw::is_raw_extension(&extension);
                let photo = if raw {
                    arke_core::thumbs::raw_photo(fs.as_ref(), &path, ZOOM_SIDE)
                } else {
                    fs.read(&path, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
                        .ok()
                        .and_then(|bytes| arke_core::thumbs::decode_photo(&bytes, ZOOM_SIDE).ok())
                };
                let image = photo.and_then(|photo| crate::media::to_render_image(photo.image));
                let _ = tx.send(AppEvent::ZoomImage { generation, image });
            });
        }
    }

    /// Displayed image size while zoomed.
    pub(super) fn zoomed_size(&self, width: u32, height: u32, scale: f32) -> gpui::Size<Pixels> {
        let actual = actual_size(width, height, scale);
        gpui::size(
            actual.width * self.previewer.zoom.scale,
            actual.height * self.previewer.zoom.scale,
        )
    }

    pub(super) fn pan_zoom(&mut self, delta: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let Some(PreviewBody::Image { width, height, .. }) = self.preview.as_ref().map(|p| &p.body)
        else {
            return;
        };
        let content = self.zoomed_size(*width, *height, scale);
        self.previewer.zoom.pan = clamp_pan(
            self.previewer.zoom.pan + delta,
            content,
            self.previewer.zoom.view.get().size,
        );
        self.sharpen_svg(scale, cx);
        cx.notify();
    }

    /// Quick Look's image area: the stage between the title and bottom bars. Computed from the
    /// window rather than measured, so the first frame and the PDF render size already match.
    pub(super) fn look_area(&self) -> gpui::Size<Pixels> {
        look_stage(self.props.screen.0)
    }

    /// Box a PDF page fits in on the stage (inside the room around it).
    pub(super) fn look_page_area(&self) -> gpui::Size<Pixels> {
        let stage = self.look_area();
        gpui::size(
            (stage.width - pdf_pad() * 2.).max(px(1.)),
            (stage.height - pdf_pad() - pdf_pad_bottom()).max(px(1.)),
        )
    }

    /// Box a PDF page is drawn in at the document zoom: the page area scaled.
    pub(super) fn look_pdf_area(&self) -> gpui::Size<Pixels> {
        let area = self.look_page_area();
        let zoom = self.doc_zoom();
        gpui::size(area.width * zoom, area.height * zoom)
    }

    /// Box a Quick Look PDF page is rendered for (logical pixels): the zoomed page area, no
    /// larger than [`PDF_ZOOM_SIDE`] device pixels on its long side (`scale` is the window's).
    pub(super) fn look_pdf_box(&self, scale: f32) -> gpui::Size<Pixels> {
        let area = self.look_pdf_area();
        let long = f32::from(area.width.max(area.height)) * scale;
        let shrink = (PDF_ZOOM_SIDE / long.max(1.)).min(1.);
        gpui::size(area.width * shrink, area.height * shrink)
    }

    /// Quick Look's document zoom (1.0 = normal).
    pub(crate) fn doc_zoom(&self) -> f32 {
        DOC_ZOOMS[self.previewer.zoom.doc.min(DOC_ZOOMS.len() - 1)]
    }

    /// Ctrl+wheel in Quick Look: `notches` (positive = in) zoom an image around `at`, or step the
    /// document zoom once per whole notch.
    pub(super) fn look_zoom_wheel(
        &mut self,
        at: Point<Pixels>,
        notches: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        ) {
            self.wheel_zoom(at, notches, scale, cx);
            return;
        }
        self.previewer.zoom.wheel += notches;
        let whole = self.previewer.zoom.wheel.trunc();
        if whole != 0. {
            self.previewer.zoom.wheel -= whole;
            // A wheel never sends anywhere near i32's range; the steps are clamped anyway.
            self.step_doc_zoom(whole.clamp(-16., 16.) as i32, cx);
        }
    }

    /// Moves the document zoom `steps` steps (clamped to [`DOC_ZOOMS`]).
    pub(super) fn step_doc_zoom(&mut self, steps: i32, cx: &mut Context<Self>) {
        let last = DOC_ZOOMS.len() - 1;
        let next = self
            .previewer
            .zoom
            .doc
            .saturating_add_signed(steps as isize)
            .min(last);
        if next != self.previewer.zoom.doc {
            self.previewer.zoom.doc = next;
            cx.notify();
        }
    }

    /// Ctrl+= / Ctrl+- (`Some(±1)`) and Ctrl+0 (`None`) while Quick Look is open; otherwise the
    /// keys pass on.
    pub(in crate::explorer) fn look_zoom_key(
        &mut self,
        steps: Option<i32>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.props.look_open {
            cx.propagate();
            return;
        }
        let image = matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        );
        match steps {
            Some(steps) if image => {
                let center = self.previewer.zoom.view.get().center();
                self.wheel_zoom(center, steps as f32, window.scale_factor(), cx);
            }
            Some(steps) => self.step_doc_zoom(steps, cx),
            None if image => {
                self.previewer.zoom.on = false;
                cx.notify();
            }
            None => self.reset_doc_zoom(cx),
        }
    }

    /// Document zoom back to 100%.
    pub(super) fn reset_doc_zoom(&mut self, cx: &mut Context<Self>) {
        if self.previewer.zoom.doc != DOC_ZOOM_NORMAL {
            self.previewer.zoom.doc = DOC_ZOOM_NORMAL;
            cx.notify();
        }
    }

    /// Plain wheel over a PDF or slides in Quick Look: scrolls the page while it can (zoomed in),
    /// then turns to the next or previous one, landing on its top or bottom so reading flows on.
    /// Returns whether the wheel was used for a page turn.
    pub(super) fn look_wheel_pages(
        &mut self,
        delta: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let (pages, scrolls) = match self.preview.as_ref().map(|p| &p.body) {
            // The fitted page isn't in a scroll view; only a zoomed one is.
            Some(PreviewBody::Pdf(view)) => (view.render.pages, self.doc_zoom() > 1.),
            Some(PreviewBody::Slides(view)) => (
                u32::try_from(view.deck.slides.len()).unwrap_or(u32::MAX),
                true,
            ),
            _ => return false,
        };
        if pages < 2 || delta.y == px(0.) {
            return false;
        }
        let down = delta.y < px(0.);
        if scrolls {
            let (offset, max) = (
                self.previewer.look_scroll.offset().y,
                self.previewer.look_scroll.max_offset().y,
            );
            let at_edge = if down {
                offset <= -max + px(0.5)
            } else {
                offset >= px(-0.5)
            };
            if !at_edge {
                self.previewer.zoom.wheel = 0.;
                return false;
            }
        }
        let line = crate::theme::scaled_px(20.);
        self.previewer.zoom.wheel += delta.y / (line * 3.);
        if self.previewer.zoom.wheel.abs() < 1. {
            return true;
        }
        self.previewer.zoom.wheel = 0.;
        let turn = if down { PageTurn::Next } else { PageTurn::Prev };
        let x = self.previewer.look_scroll.offset().x;
        let before = self.look_page();
        self.turn_pdf_page(turn, cx);
        // At the first or last page nothing turns and the page stays where it is.
        if self.look_page() != before {
            self.previewer.look_scroll.set_offset(point(x, px(0.)));
            if !down {
                // Going back lands at the page's end.
                self.previewer.look_scroll.scroll_to_bottom();
            }
        }
        true
    }

    /// The PDF page or slide Quick Look shows (or is about to).
    pub(super) fn look_page(&self) -> Option<usize> {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Pdf(view)) => {
                Some(view.pending.map_or(view.page, |(page, _)| page) as usize)
            }
            Some(PreviewBody::Slides(view)) => Some(view.page),
            _ => None,
        }
    }
}

#[cfg(test)]
mod zoom_tests {
    use super::super::quick_look::look_card;
    use super::*;
    use crate::theme;

    #[test]
    fn fit_and_clamp() {
        let view = Bounds::new(
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(20.)),
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(300.)),
        );
        // Wide image: fills the width with space above and below.
        let fit = fit_rect(view, 800, 200);
        assert_eq!(
            fit.size,
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(100.))
        );
        assert_eq!(
            fit.origin,
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(120.))
        );
        // Larger than the view: can't drag past the edges. Smaller: centered.
        let content = gpui::size(
            crate::theme::scaled_px(1000.),
            crate::theme::scaled_px(200.),
        );
        let p = clamp_pan(
            point(crate::theme::scaled_px(50.), px(-80.)),
            content,
            view.size,
        );
        assert_eq!(p, point(px(0.), crate::theme::scaled_px(50.)));
        let p = clamp_pan(point(px(-900.), px(0.)), content, view.size);
        assert_eq!(p.x, px(-600.));
    }

    /// A mouse notch zooms one step as before; the small deltas of a touchpad pinch count for more,
    /// in either direction, and a pinch event zooms by exactly its scale change.
    #[test]
    fn a_pinch_zooms_in_proportion() {
        let line = px(20.);
        let notch = wheel_notches(line * 3., line);
        assert!((notch - 1.).abs() < 1e-6);
        assert!((wheel_notches(-line * 3., line) + 1.).abs() < 1e-6);
        assert!((wheel_notches(line * 6., line) - 2.).abs() < 1e-6);
        let small = wheel_notches(line * 0.3, line);
        assert!((small - 0.1 * PRECISE_GAIN).abs() < 1e-6, "{small}");
        assert!(wheel_notches(-line * 0.3, line) < 0.);
        // A pinch of +20 % is the ZOOM_STEP; the opposite spread undoes it.
        let step = pinch_notches(ZOOM_STEP - 1.);
        assert!((step - 1.).abs() < 1e-5, "{step}");
        let out = pinch_notches(1. / ZOOM_STEP - 1.);
        assert!((out + 1.).abs() < 1e-5, "{out}");
        assert!((ZOOM_STEP.powf(pinch_notches(0.5)) - 1.5).abs() < 1e-5);
        assert_eq!(pinch_notches(0.), 0.);
    }

    /// Zoomed in, an SVG is drawn again from its vectors for the part on screen: at least as many
    /// pixels wide as shown, however far the whole picture is past what one drawing can hold; a
    /// little more zoom or a short pan asks nothing, a lot more does; a raster is not one.
    #[test]
    fn a_zoomed_svg_is_drawn_at_the_size_shown() {
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let parsed = renderer
            .parse_svg(
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="100" height="50" fill="red"/></svg>"#,
            )
            .expect("parsed");
        let (picture, zoom) = ((1600_u32, 800_u32), 8.);
        let content = gpui::size(px(1600. * zoom), px(800. * zoom));
        let view = gpui::size(px(1000.), px(800.));
        let visible = visible_part(point(px(-3000.), px(-1000.)), content, view);
        let shown = (f32::from(content.width), f32::from(content.height));
        let limit = gpui::MAX_SVG_SIDE as f32;
        let wish = svg_wish(visible, shown, zoom, limit);
        let sharp = draw_sharp(&renderer, &parsed, picture, wish).expect("drawn");
        // The whole picture would be 12800 pixels wide, more than a drawing holds: the part is.
        let drawn = sharp.image.size(0);
        assert!(drawn.width.0 >= 1000 && drawn.height.0 >= 800, "{drawn:?}");
        assert!(drawn.width.0 <= gpui::MAX_SVG_SIDE.cast_signed());
        assert!(sharp.covers(visible));
        assert!(sharp.full_width as f32 >= shown.0);
        // A notch less than the one it was drawn with, or panning inside it: nothing to draw.
        assert!(sharp.serves(visible, shown.0));
        assert!(sharp.serves(visible, shown.0 * 1.1));
        assert!(!sharp.serves(visible, shown.0 * 1.5));
        // Panned out of what it holds: drawn again.
        let away = visible_part(point(px(-9000.), px(-1000.)), content, view);
        assert!(!sharp.serves(away, shown.0));
        // Where one drawing can't hold the part, it is no finer than shown and no bigger than the
        // limit.
        let tight = svg_wish(visible, shown, zoom, 1100.);
        assert!((tight.scale - zoom).abs() < f32::EPSILON, "{tight:?}");
        // The margin gives way first: what is visible is in it whole.
        let width = (tight.part[2] - tight.part[0]) * shown.0;
        assert!(width <= 1101., "{width} px of 1100");
        assert!(tight.part[0] <= visible[0] && tight.part[2] >= visible[2]);
    }

    /// Only an SVG is drawn again; a picture decoded from pixels keeps the way it zooms.
    #[test]
    fn only_svg_files_are_drawn_again() {
        assert!(is_svg_path(std::path::Path::new(r"C:\art\Logo.SVG")));
        assert!(!is_svg_path(std::path::Path::new(r"C:\art\photo.png")));
        assert!(!is_svg_path(std::path::Path::new(r"C:\art\svg")));
    }

    /// Fit mode shrinks large images but leaves small ones at actual size, centered.
    #[test]
    fn small_images_are_not_enlarged() {
        let view = Bounds::new(
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(20.)),
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(300.)),
        );
        // 64 × 48 at 100 %: drawn 64 × 48 in the middle, not stretched to 400 × 300.
        let shown = shown_rect(view, 64, 48, 1.);
        assert_eq!(
            shown.size,
            gpui::size(crate::theme::scaled_px(64.), crate::theme::scaled_px(48.))
        );
        assert_eq!(shown.origin, point(px(10. + 168.), px(20. + 126.)));
        // At 200 % scaling its actual size is half that in logical pixels.
        assert_eq!(
            shown_rect(view, 64, 48, 2.).size,
            gpui::size(crate::theme::scaled_px(32.), crate::theme::scaled_px(24.))
        );
        // Larger than the view: same as fit.
        assert_eq!(shown_rect(view, 800, 200, 1.), fit_rect(view, 800, 200));
    }

    /// Quick Look takes most of the window, keeps a margin on small windows and stops growing on
    /// big screens; the stage is what's left under the title bar and above the bottom bar.
    #[test]
    fn quick_look_card_follows_the_window() {
        let card = look_card(gpui::size(
            crate::theme::scaled_px(1280.),
            crate::theme::scaled_px(800.),
        ));
        assert!(
            card.width > crate::theme::scaled_px(1100.)
                && card.width <= crate::theme::scaled_px(1280.) - theme::ql_margin() * 2.
        );
        assert!(
            card.height > crate::theme::scaled_px(680.)
                && card.height <= crate::theme::scaled_px(800.) - theme::ql_margin() * 2.
        );
        let small = look_card(gpui::size(
            crate::theme::scaled_px(300.),
            crate::theme::scaled_px(300.),
        ));
        assert_eq!(
            small,
            gpui::size(crate::theme::scaled_px(252.), crate::theme::scaled_px(252.))
        );
        let huge = look_card(gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        ));
        assert_eq!(huge, gpui::size(theme::ql_max_w(), theme::ql_max_h()));
        let stage = look_stage(gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        ));
        assert_eq!(
            stage.height,
            theme::ql_max_h() - theme::h_bar() - theme::h_ctx() - px(2.)
        );
        // The stage takes the card's whole width.
        assert_eq!(stage.width, theme::ql_max_w());
        // A window too small for a card still gets a positive size.
        let tiny = look_stage(gpui::size(
            crate::theme::scaled_px(10.),
            crate::theme::scaled_px(10.),
        ));
        assert!(tiny.width > px(0.) && tiny.height > px(0.));
    }

    /// Dragging an edge of the centered card changes that side by twice the move (so the edge
    /// follows the pointer), within the smallest card and the window, and leaves the other side
    /// as it was.
    #[test]
    fn dragging_a_card_edge_sizes_one_side() {
        use super::super::quick_look::{LookEdge, dragged_look, look_card_sized};
        let window = gpui::size(
            crate::theme::scaled_px(1200.),
            crate::theme::scaled_px(800.),
        );
        let start = look_card_sized(window, (None, None));
        let by = |edge, dx: f32, dy: f32, user| {
            dragged_look(
                window,
                start,
                edge,
                point(crate::theme::scaled_px(dx), crate::theme::scaled_px(dy)),
                user,
            )
        };
        // The right edge 50 px in: 100 px narrower; the left edge in by 50 does the same.
        let (width, height) = by(LookEdge::Right, -50., 0., (None, None));
        assert_eq!(width, Some(start.width - crate::theme::scaled_px(100.)));
        assert_eq!(height, None, "the height stays automatic");
        assert_eq!(by(LookEdge::Left, 50., 0., (None, None)).0, width);
        // The bottom edge in by 40: the width the user had is kept.
        let kept = Some(crate::theme::scaled_px(700.));
        let (width, height) = by(LookEdge::Bottom, 0., -40., (kept, None));
        assert_eq!(width, kept);
        assert_eq!(height, Some(start.height - crate::theme::scaled_px(80.)));
        // Dragged far in, it stops at the smallest card; far out, at the window less its margin.
        let smallest = look_card_sized(window, (Some(px(1.)), Some(px(1.))));
        assert!(smallest.width >= crate::theme::scaled_px(360.));
        assert_eq!(
            by(LookEdge::Top, 0., 5000., (None, None)).1,
            Some(smallest.height)
        );
        let largest = look_card_sized(window, (Some(px(1e6)), Some(px(1e6))));
        assert_eq!(
            by(LookEdge::Right, 5000., 0., (None, None)).0,
            Some(largest.width)
        );
        assert!(largest.width < window.width && largest.height < window.height);
        // A size the user gave beats the automatic cap on a big screen, up to the window.
        let big = gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        );
        let wide = look_card_sized(big, (Some(theme::ql_max_w() + px(200.)), None));
        assert_eq!(wide.width, theme::ql_max_w() + px(200.));
        assert_eq!(wide.height, theme::ql_max_h());
    }
}
