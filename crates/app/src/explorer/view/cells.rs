// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The parts of a row: the name as shown and its rename box, icons and thumbnails, the size,
//! date and location cells, and the row's wash.

use rust_i18n::t;
use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::file_look::Look;
use arke_core::filetype::{FileKind, file_kind};
use arke_core::format::format_size_column;
use arke_core::path::NameError;
use gpui::{
    AnyElement, App, Div, Entity, MouseButton, ObjectFit, Pixels, RenderImage, SharedString,
    Window, anchored, deferred, div, img, prelude::*, px, svg,
};

use super::super::told_highlight;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::media::ItemPicture;
use crate::shell::{KnownFolder, SystemIcon};
use crate::text_input::TextInput;
use crate::{system_look, theme};

/// Widest the rename problem message gets before wrapping.
fn rename_balloon_w() -> gpui::Pixels {
    crate::theme::scaled_px(440.)
}

/// Display name: with extensions hidden, files show only the stem (folders and dot-names
/// unchanged).
/// Name as displayed: the file name only (nested tree rows are named by their relative path),
/// without the extension unless `show_ext`. Shortcuts never show theirs, as in File Explorer
/// (#889).
pub(crate) fn shown_name(entry: &Entry, show_ext: bool) -> SharedString {
    let name = match arke_core::tree::leaf(&entry.name) {
        // A drive a search of the whole PC found, named by its path.
        "" => &*entry.name,
        leaf => leaf,
    };
    let show_ext = show_ext && !arke_core::filetype::never_shows_extension(entry);
    if show_ext || entry.is_dir_like() {
        return SharedString::from(name.to_owned());
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => SharedString::from(name[..dot].to_owned()),
        _ => SharedString::from(name.to_owned()),
    }
}

/// [`shown_name`] for a file known by its path alone, as Home's recent files are.
pub(crate) fn shown_file_name(path: &Path, show_ext: bool) -> SharedString {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let file = Entry::new(name, arke_core::EntryKind::File, 0, None, 0);
    shown_name(&file, show_ext)
}

/// A list row's highlight: its selection background, cursor ring, hover wash and drop target.
/// It stays [`theme::row_wash_inset`] inside the row at the top and bottom, so neighbouring
/// highlighted rows keep a gap, as in File Explorer (#448), while the whole row stays the pointer
/// target. It lies under the row's content and follows the row's hover and the drag over it
/// through the row's `group`; `drop_ok` is the row's own answer to that drag (`None`: the row
/// isn't a drop target).
pub(in crate::explorer) fn row_wash(
    ix: usize,
    group: &SharedString,
    is_selected: bool,
    is_cursor: bool,
    focused: bool,
    drop_ok: Option<Rc<Cell<bool>>>,
) -> gpui::Div {
    let inset = theme::row_wash_inset();
    div()
        .debug_selector(move || format!("row-wash-{ix}"))
        .absolute()
        .left_0()
        .right_0()
        .top(inset)
        .bottom(inset)
        .rounded(theme::r_row())
        .border_1()
        .border_color(if is_cursor && focused {
            theme::signal_line()
        } else {
            theme::clear()
        })
        .when(is_selected, |d| d.bg(theme::list_selection(focused)))
        .when(!is_selected, |d| {
            d.group_hover(group.clone(), |s| s.bg(theme::wash()))
        })
        .when_some(drop_ok, |d, drop_ok| {
            told_highlight(d, group.clone(), drop_ok)
        })
}

/// Over a row or a tile just copied (Ctrl+C, Copy): the accent's wash once more, fading out, as a
/// light sign the copy went through. File Explorer shows nothing for a copy (cut items fade
/// instead, and stay faded). Drawn under the item's content, where a row's wash is; `serial`
/// tells copies apart, so each one flashes anew.
pub(in crate::explorer) fn copy_flash(serial: u64, tile: bool) -> impl IntoElement {
    use gpui::AnimationExt as _;
    let inset = theme::row_wash_inset();
    div()
        .debug_selector(|| "copy-flash".to_owned())
        .absolute()
        .left_0()
        .right_0()
        .when(tile, |d| d.top_0().bottom_0().rounded(theme::r_8()))
        .when(!tile, |d| {
            d.top(inset).bottom(inset).rounded(theme::r_row())
        })
        .with_animation(
            ("copy-flash", usize::try_from(serial).unwrap_or(0)),
            gpui::Animation::new(crate::motion::FLASH),
            |el, t| el.bg(theme::blend(theme::signal_wash(), theme::clear(), t)),
        )
}

/// The rename box's height in a Details row `row` high: 24, or the row's height in a shorter
/// (compact) row, like Explorer's box filling its compact row.
pub(in crate::explorer) fn rename_box_h(row: Pixels) -> Pixels {
    row.min(theme::s_24())
}

/// Space between the rename box's edge and its text: its padding plus the 1 px border.
fn rename_inset() -> gpui::Pixels {
    crate::theme::scaled_px(4. + 1.)
}

/// Names of the entries in `range` (indexes past the end are skipped).
pub(super) fn names_in(entries: &[Entry], range: Range<usize>) -> Vec<Arc<str>> {
    range
        .filter_map(|ix| entries.get(ix).map(|e| Arc::clone(&e.name)))
        .collect()
}

/// Listener for a press on an item's name.
pub(in crate::explorer) type NamePress = Box<dyn Fn(&gpui::MouseDownEvent, &mut Window, &mut App)>;

/// The most rows the rename box under an icon grows to; a longer name scrolls inside it (#982).
/// Ten rows of a tile's 12 px text show a name of about 120 characters whole at medium icons.
pub(crate) const RENAME_MAX_LINES: usize = 10;

/// Where a rename box sits, which decides its shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::explorer) enum RenamePlace {
    /// A Details or column row: one line, pulled left by its inset, so the text stays exactly
    /// where the name was drawn instead of jumping right when renaming starts.
    Row,
    /// Under an icon, or over a photo on the photo wall: as wide as the tile, the name wrapped onto
    /// as many centered rows as it takes, the box growing down over the items below as File
    /// Explorer's does (#982, #2773).
    Tile,
}

/// Name text, or the inline rename box with its problem message (if any) underneath.
///
/// `place`: see [`RenamePlace`]. Off a row the box spans the tile's width: tiles center their
/// children, so without a width it would shrink to its border and hide the name (#38). Under an
/// icon it keeps `box_h` of the tile's layout, and what it grows past that covers the items below
/// ([`OverItems`]); the text wraps there only while the input is set to (`TextInput::set_wrap`,
/// see `Explorer::rename_wrap`).
///
/// `on_press`: a press on the name itself (not the space after it), for click-to-rename (#89).
/// `after`: what stands right after the name, which gives way to it: the item's tags (#312).
pub(in crate::explorer) fn name_cell(
    entry: &Entry,
    rename: Option<(Entity<TextInput>, Option<NameError>)>,
    shown: impl IntoElement,
    place: RenamePlace,
    on_press: Option<NamePress>,
    box_h: Pixels,
    after: Option<Div>,
) -> AnyElement {
    match rename {
        Some((input, problem)) => {
            let rename_box = div()
                .debug_selector(|| "rename-box".to_owned())
                // Tab and Shift+Tab here go to the next and previous item (`explorer/ops.rs`).
                .key_context("RenameBox")
                // Presses stay in the box: the row under it would take focus back to the list,
                // which commits the rename, and a double-click would open the file (#69).
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .map(|d| match place {
                    RenamePlace::Row => d.relative().flex_1().ml(-rename_inset()).h(box_h),

                    // Over the items below: the pointer reaches none of them through it, and the
                    // text is the tile label's size, so the name breaks where the label did.
                    RenamePlace::Tile => d
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .min_h(box_h)
                        .text_size(theme::fs_12())
                        .block_mouse_except_scroll(),
                })
                .min_w_0()
                // Shorter than its usual 24 (a compact row): a tighter line keeps the text whole.
                .when(box_h < theme::s_24(), |d| {
                    d.line_height(gpui::relative(theme::LH_TIGHT))
                })
                .px(rename_inset() - px(1.))
                .flex()
                .items_center()
                .rounded(theme::r_4())
                .bg(theme::surface())
                .border_1()
                .border_color(if problem.is_some() {
                    theme::danger()
                } else {
                    theme::signal_line()
                })
                // Screen readers name the box "Rename".
                .when(crate::a11y::active(), |d| {
                    d.child(crate::a11y::label_scope(t!("menu.rename").into_owned().into()))
                })
                .child(input)
                .when(crate::a11y::active(), |d| {
                    d.child(crate::a11y::end_label_scope())
                })
                .children(problem.map(rename_balloon));
            match place {
                RenamePlace::Row => rename_box.into_any_element(),
                // The tile's layout keeps the one line's height; the box over it grows down.
                RenamePlace::Tile => div()
                    .relative()
                    .w_full()
                    .flex_none()
                    .h(box_h)
                    .child(OverItems::new(rename_box))
                    .into_any_element(),
            }
        }
        None => div()
            .flex_1()
            .min_w_0()
            .flex()
            .child(
                div()
                    .debug_selector({
                        let name = Arc::clone(&entry.name);
                        move || format!("name:{name}")
                    })
                    .min_w_0()
                    .truncate()
                    .child(shown)
                    .when_some(on_press, |d, press| {
                        d.on_mouse_down(MouseButton::Left, press)
                    }),
            )
            .children(after.map(|after| after.pl(theme::s_6())))
            .into_any_element(),
    }
}

/// Why the typed name can't be used, right under the rename box like Explorer's balloon. Deferred
/// so it draws over the rows below instead of being clipped by the list.
fn rename_balloon(problem: NameError) -> impl IntoElement {
    // Zero-size anchor at the box's bottom-left corner.
    div().absolute().left_0().bottom_0().child(
        deferred(
            anchored()
                .offset(gpui::point(px(0.), theme::s_4()))
                .snap_to_window_with_margin(theme::s_8())
                .child(
                    div()
                        .id("rename-problem")
                        .a11y_live(gpui::Role::Alert, problem.to_string())
                        .occlude()
                        .max_w(rename_balloon_w())
                        .px(theme::s_8())
                        .py(theme::s_6())
                        .rounded(theme::r_8())
                        .bg(theme::overlay())
                        .shadow(theme::elev_float())
                        .border_1()
                        .border_color(theme::danger())
                        .text_size(theme::fs_12())
                        .text_color(theme::text())
                        .whitespace_normal()
                        .child(problem.to_string()),
                ),
        )
        .with_priority(1),
    )
}

/// Its child laid out in place but drawn after everything else, as `gpui::deferred` draws, so the
/// rename box under an icon covers the tiles below it, which are drawn later; unlike `deferred`,
/// clipped to the list as the tile is, so where it grows past the list's edge it doesn't cover
/// the bars around the list.
pub(super) struct OverItems {
    child: Option<AnyElement>,
}

impl OverItems {
    fn new(child: impl IntoElement) -> Self {
        Self {
            child: Some(child.into_any_element()),
        }
    }
}

impl gpui::Element for OverItems {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        let layout = match self.child.as_mut() {
            Some(child) => child.request_layout(window, cx),
            None => window.request_layout(gpui::Style::default(), [], cx),
        };
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        if let Some(child) = self.child.take() {
            let offset = window.element_offset();
            let clip = window.content_mask();
            window.defer_draw(child, offset, 0, Some(clip));
        }
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// The picture of an item that is in no folder listed (the Recycle Bin's; a view of a folder or of
/// search results draws by [`super::decor::Decoration`]): its thumbnail or own icon if available
/// (thumbnails fill `image_size`), else the layered kind icon (`icon_size`), with the shortcut
/// arrow of a symlink or junction.
pub(crate) fn entry_visual(
    entry: &Entry,
    image: Option<ItemPicture>,
    image_size: Pixels,
    icon_size: Pixels,
    scale: f32,
) -> AnyElement {
    let visual = match image {
        Some(own) if own.own_icon => file_icon(own.image, image_size),
        Some(own) => own_visual(own.image, image_size, icon_size, scale),
        None => entry_icon(entry, icon_size),
    };
    if entry.is_link() {
        return super::super::details::with_link_badge(visual, icon_size);
    }
    visual
}

/// The current user's known folders (Desktop, Downloads, ...) in or under a folder being listed,
/// by path key, from the [`crate::known_places::KnownMap`]: the shell finds them where they are, a
/// moved one (`D:\Downloads`) too (#915, #1820). Made once per frame; in nearly every folder it
/// holds none, and then asks nothing of a row.
pub(crate) struct KnownHere {
    dir: PathBuf,
    places: Vec<(String, KnownFolder)>,
}

impl KnownHere {
    /// The known folders with an icon of their own ([`known_folder_icon`]) in or under `dir`.
    pub(crate) fn new(dir: &Path, known: &crate::known_places::KnownMap) -> Self {
        let mut dir_key = None;
        let mut found = Vec::new();
        for (key, kind) in known.folders() {
            if known_glyph(kind).is_none() {
                continue;
            }
            let here: &str = dir_key.get_or_insert_with(|| arke_core::path::key(dir));
            // No folder: the hits of a search of the whole PC, named by their whole path.
            if here.is_empty() || (key != here && arke_core::path::key_within(key, here)) {
                found.push((key.to_owned(), kind));
            }
        }
        Self {
            dir: if found.is_empty() {
                PathBuf::new()
            } else {
                dir.to_path_buf()
            },
            places: found,
        }
    }

    /// Whether no known folder is in or under the folder listed.
    pub(crate) const fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// Which known folder `entry` (an item of the folder listed) is, if any.
    pub(crate) fn of(&self, entry: &Entry) -> Option<KnownFolder> {
        if self.places.is_empty() || !entry.is_dir_like() {
            return None;
        }
        let key = arke_core::path::key(&self.dir.join(&*entry.name));
        self.places
            .iter()
            .find(|(place, _)| *place == key)
            .map(|&(_, kind)| kind)
    }
}

/// The place icon whose color and glyph a known folder wears in the list, or `None` for one that
/// keeps the plain folder (the user's own folder).
pub(super) const fn known_glyph(kind: KnownFolder) -> Option<Icon> {
    match kind {
        KnownFolder::Profile => None,
        KnownFolder::Desktop => Some(Icon::KfDesktop),
        KnownFolder::Downloads => Some(Icon::KfDownload),
        KnownFolder::Documents => Some(Icon::KfDocuments),
        KnownFolder::Pictures => Some(Icon::KfPictures),
        KnownFolder::Music => Some(Icon::KfMusic),
        KnownFolder::Videos => Some(Icon::KfVideos),
    }
}

/// A known folder's icon in the list (#915), as File Explorer draws them: Arke's own folder
/// ([`kind_icon`]'s layers, small or large) with the folder's glyph on its front flap, in the
/// color the sidebar gives that place. Never Windows' icon for it. `None` for a known folder that
/// keeps the plain folder.
pub(crate) fn known_folder_icon(kind: KnownFolder, size: Pixels) -> Option<gpui::Div> {
    let place = known_glyph(kind)?;
    let glyph = place.folder_glyph()?;
    let color = theme::folder_glyph_color(place)?;
    let layer = |icon: Icon, color: gpui::Rgba| {
        svg()
            .absolute()
            .top_0()
            .left_0()
            .size(size)
            .path(icon.path())
            .text_color(color)
    };
    let base = div().relative().size(size).flex_none();
    let (back, front) = theme::folder_colors();
    let folder = if is_small(size) {
        base.child(layer(Icon::FolderBack, back))
            .child(layer(Icon::FolderFront, front))
    } else {
        let (deep, paper, lip) = theme::folder_depth_colors();
        base.child(layer(Icon::FolderLgBack, deep))
            .child(layer(Icon::FolderLgPaper, paper))
            .child(layer(Icon::FolderLgFront, front))
            .child(layer(Icon::FolderLgLip, lip))
    };
    Some(folder.child(layer(glyph, color)))
}

/// The play mark on a video's frame in the icons view (#481): a small round badge in the
/// picture's bottom-right corner, on the overlay surface like the app's other badges. `frame` is
/// drawn contained in a `side` square, so the mark sits on the picture, not on the space beside
/// it. `None` for an image drawn as an icon (a video's type icon, see [`own_visual`]: `icon` is
/// the icon size on a display scaled by `scale`), and on tiles smaller than large icons.
pub(super) fn video_badge(
    frame: &RenderImage,
    side: Pixels,
    icon: Pixels,
    scale: f32,
) -> Option<AnyElement> {
    let frame_size = frame.size(0);
    let (w, h) = (frame_size.width.0 as f32, frame_size.height.0 as f32);
    // Small and medium icons have no room for it beside the picture's own content.
    if is_system_icon_image(frame_size.width.0, frame_size.height.0, icon, scale)
        || h <= 0.
        || side < theme::scaled_px(72.)
    {
        return None;
    }
    let side_px = f32::from(side);
    // The empty bands beside a contained picture.
    let (band_x, band_y) = if w >= h {
        (0., (side_px - side_px * h / w) / 2.)
    } else {
        ((side_px - side_px * w / h) / 2., 0.)
    };
    let mark = (side * 0.14).max(theme::s_16()).min(theme::s_24());
    let inset = theme::s_4();
    Some(
        div()
            .debug_selector(|| "video-badge".to_owned())
            .absolute()
            .right(px(band_x) + inset)
            .bottom(px(band_y) + inset)
            .size(mark)
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::R_FULL)
            .bg(theme::overlay())
            .shadow(theme::elev_tooltip())
            .child(
                svg()
                    .path(Icon::PlayBadge.path())
                    .size(mark * 0.6)
                    .text_color(theme::text()),
            )
            .into_any_element(),
    )
}

/// The default app's badge on Arke's own type icons (#280): its side as a share of the icon's,
/// the corner the icons' letters keep clear of.
const APP_BADGE_SHARE: f32 = 0.42;
/// Icons drawn smaller than this (at 100% interface scale) get no badge: in a list it would hide
/// the picture, which says there what the file is.
const APP_BADGE_MIN_ICON: f32 = 32.;
/// The badge's largest side up to large icons (at 100% interface scale): their icons grew from 64
/// to 80 (#1301) and the badge stayed as it was. Extra large icons keep their share.
const APP_BADGE_LARGE_MAX: f32 = 32.;

/// How big the default app's badge is on a type icon drawn `icon` wide (#280); `None` for an
/// icon too small to carry one. Sizes: [`APP_BADGE_SHARE`], [`APP_BADGE_MIN_ICON`],
/// [`APP_BADGE_LARGE_MAX`].
pub(crate) fn app_badge_side(icon: Pixels) -> Option<Pixels> {
    (icon >= theme::scaled_px(APP_BADGE_MIN_ICON)).then(|| {
        let side = icon * APP_BADGE_SHARE;
        if icon <= theme::scaled_px(f32::from(theme::TILE_LARGE.icon)) {
            side.min(theme::scaled_px(APP_BADGE_LARGE_MAX))
        } else {
            side
        }
    })
}

/// `visual`, an item's icon `icon` wide, with the icon of the app that opens it (`badge`, see
/// [`crate::media::MediaKey::app_badge`]) in its bottom-right corner, as File Explorer's type
/// icons carry the app's (#280). `visual` as it is without a badge.
pub(crate) fn with_app_badge(
    visual: AnyElement,
    badge: Option<Arc<RenderImage>>,
    icon: Pixels,
) -> AnyElement {
    let (Some(badge), Some(side)) = (badge, app_badge_side(icon)) else {
        return visual;
    };
    div()
        .relative()
        .size(icon)
        .flex_none()
        .child(visual)
        .child(
            div()
                .debug_selector(|| "app-badge".to_owned())
                .absolute()
                .right_0()
                .bottom_0()
                .size(side)
                .child(img(badge).size(side).object_fit(ObjectFit::Contain)),
        )
        .into_any_element()
}

/// Whether `dir` is a server whose items are its shares, drawn with the network share's icon.
pub(crate) fn lists_shares(dir: Option<&Path>) -> bool {
    dir.and_then(arke_core::net::share_server).is_some()
}

/// Whether a picture `width` by `height` pixels is a system icon, which is asked for at the
/// physical size the kind icon is drawn at ([`crate::media::icon_source_px`]), rather than a
/// thumbnail, which is decoded at a bigger one. Icons are squares, so it is the longest side that
/// has to fit: a portrait photo's width alone does (63 by 128 for a 419 by 858 picture, #1265).
pub(super) fn is_system_icon_image(width: i32, height: i32, icon_size: Pixels, scale: f32) -> bool {
    let limit = crate::media::icon_source_px(f32::from(icon_size), scale);
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(w), Ok(h)) => w.max(h) <= limit,
        _ => false,
    }
}

/// The icon in a file itself, a program's or a shortcut's, `size` wide: as big as a thumbnail, as
/// in File Explorer (#2315). Also a folder's custom icon in the sidebar and on the tabs.
pub(crate) fn file_icon(icon: Arc<RenderImage>, size: Pixels) -> AnyElement {
    img(icon)
        .debug_selector(|| "file-icon".to_owned())
        .size(size)
        .flex_none()
        .object_fit(ObjectFit::Contain)
        .into_any_element()
}

/// An item's own picture: its thumbnail, `image_size` wide, or the icon of its type or the one its
/// folder was given, `icon_size` wide.
pub(super) fn own_visual(
    image: Arc<RenderImage>,
    image_size: Pixels,
    icon_size: Pixels,
    scale: f32,
) -> AnyElement {
    // System icons are squares asked for at the size they are drawn at (the icon size on a display
    // scaled by `scale`) and keep icon size; thumbnails are decoded bigger and fill the image
    // area, and so does a photo's preview standing in for one, however small.
    let frame = image.size(0);
    let size = if is_system_icon_image(frame.width.0, frame.height.0, icon_size, scale)
        && !crate::media::is_preview(&image)
    {
        icon_size
    } else {
        image_size
    };
    img(image)
        .size(size)
        .flex_none()
        .rounded(theme::r_4())
        .object_fit(ObjectFit::Contain)
        .into_any_element()
}

/// A folder holding pictures in the icons view (#324): the large folder icon with its pictures,
/// two small prints on a transparent square (`pictures`, made by the media cache), between the
/// folder's back and its front flap, so they look tucked into it. They replace the sheet of paper
/// the plain large folder shows.
///
/// With the system's icons folders show none (`MediaKey::shows_pictures`).
pub(crate) fn folder_with_pictures(pictures: Arc<RenderImage>, size: Pixels) -> AnyElement {
    let layer = |icon: Icon, color: gpui::Rgba| {
        svg()
            .absolute()
            .top_0()
            .left_0()
            .size(size)
            .path(icon.path())
            .text_color(color)
    };
    let (deep, _, lip) = theme::folder_depth_colors();
    let (_, front) = theme::folder_colors();
    div()
        .debug_selector(|| "folder-pictures".to_owned())
        .relative()
        .size(size)
        .flex_none()
        .child(layer(Icon::FolderLgBack, deep))
        .child(
            img(pictures)
                .absolute()
                .top_0()
                .left_0()
                .size(size)
                .object_fit(ObjectFit::Contain),
        )
        .child(layer(Icon::FolderLgFront, front))
        .child(layer(Icon::FolderLgLip, lip))
        .into_any_element()
}

/// A kind's icon: folders are two amber layers, or the system's folder (`crate::system_look`), and
/// files a picture of their kind (`crate::file_icons`). Where the file is known, [`entry_icon`] or
/// [`typed_icon`] tell more.
pub(crate) fn kind_icon(kind: FileKind, size: Pixels) -> AnyElement {
    if kind == FileKind::Folder {
        return system_look::icon(
            || SystemIcon::Folder,
            size,
            move || own_kind_icon(kind, size),
        );
    }
    own_kind_icon(kind, size)
}

/// Arke's own icon of `kind`.
fn own_kind_icon(kind: FileKind, size: Pixels) -> AnyElement {
    let layer = |icon: Icon, color: gpui::Rgba| {
        svg()
            .absolute()
            .top_0()
            .left_0()
            .size(size)
            .path(icon.path())
            .text_color(color)
    };
    if kind == FileKind::Folder {
        let base = div().relative().size(size).flex_none();
        let (back, front) = theme::folder_colors();
        if is_small(size) {
            return base
                .child(layer(Icon::FolderBack, back))
                .child(layer(Icon::FolderFront, front))
                .into_any_element();
        }
        // Large: a deeper back panel, a sheet of paper peeking out and a lit front flap edge, so
        // the folder has depth next to thumbnails instead of being a flat block.
        let (deep, paper, lip) = theme::folder_depth_colors();
        return base
            .child(layer(Icon::FolderLgBack, deep))
            .child(layer(Icon::FolderLgPaper, paper))
            .child(layer(Icon::FolderLgFront, front))
            .child(layer(Icon::FolderLgLip, lip))
            .into_any_element();
    }
    crate::file_icons::icon(Look::of(kind, ""), size)
}

/// The icon of a file of `kind` with the lowercase extension `ext`, which tells formats sharing a
/// kind apart ([`Look`]); a folder's for a folder.
pub(crate) fn typed_icon(kind: FileKind, ext: &str, size: Pixels) -> AnyElement {
    if kind == FileKind::Folder {
        return kind_icon(kind, size);
    }
    let look = Look::of(kind, ext);
    system_look::icon(
        || SystemIcon::Type(ext.to_owned()),
        size,
        move || crate::file_icons::icon(look, size),
    )
}

/// Arke's own icon where [`typed_icon`] would draw the one in use, to choose between the two.
pub(crate) fn arke_icon(kind: FileKind, ext: &str, size: Pixels) -> AnyElement {
    if kind == FileKind::Folder {
        own_kind_icon(kind, size)
    } else {
        crate::file_icons::icon(Look::of(kind, ext), size)
    }
}

/// The system's own icon, likewise.
pub(crate) fn system_icon(kind: FileKind, ext: &'static str, size: Pixels) -> AnyElement {
    let of = if kind == FileKind::Folder {
        SystemIcon::Folder
    } else {
        SystemIcon::Type(ext.to_owned())
    };
    system_look::sample(of, size, move || arke_icon(kind, ext, size))
}

/// [`typed_icon`] for an item of a listing.
pub(crate) fn entry_icon(entry: &Entry, size: Pixels) -> AnyElement {
    typed_icon(file_kind(entry), entry.extension(), size)
}

/// [`typed_icon`] for a file known by its path alone.
pub(crate) fn path_icon(path: &Path, size: Pixels) -> AnyElement {
    let ext = path
        .extension()
        .map_or_default(|e| e.to_string_lossy().to_lowercase());
    typed_icon(arke_core::filetype::kind_for_extension(&ext), &ext, size)
}

/// Folder icons at or below this size count as small (list, Ctrl+T, menus)
fn small_icon() -> gpui::Pixels {
    crate::theme::scaled_px(20.)
}

/// Whether an icon this large has the small drawing: a hair over it too, as one that springs back
/// to that size (`motion::Swell`) goes a little past it and would change its drawing on the way.
fn is_small(size: gpui::Pixels) -> bool {
    size < small_icon() + crate::theme::scaled_px(1.)
}

/// Size column: files show their own size; folders use the background result (a dim "…" or the last
/// value while computing).
/// The Location column's cell, `width` wide. A path that doesn't fit loses its middle, as in
/// Explorer: the drive and the first folders stay, and so does the folder the hit is in.
pub(crate) fn location_box(width: Pixels) -> gpui::Div {
    div()
        .w(width)
        .flex_none()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
}

/// Where a search hit is, as its Location column shows it. `base` is the folder searched when
/// that isn't the one shown ("Search in this folder").
pub(in crate::explorer) fn hit_location(base: Option<&Path>, hit: &arke_core::SearchHit) -> String {
    let parent = Path::new(&*hit.rel)
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    match (base, parent) {
        (Some(base), Some(parent)) => arke_core::path::shown_text(&base.join(parent)),
        (Some(base), None) => arke_core::path::shown_text(base),
        (None, Some(parent)) => parent.display().to_string(),
        (None, None) => t!("list.here").into_owned(),
    }
}

/// The Size column's cell without its text, `width` wide: at its right edge, in the other detail
/// columns' size (#2752).
pub(crate) fn size_box(width: Pixels) -> gpui::Div {
    div()
        .w(width)
        .flex_none()
        .flex()
        .justify_end()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
}

/// The Size column's cell, `width` wide (the folder's own column, or the app-wide one).
pub(in crate::explorer) fn size_cell(
    entry: &Entry,
    folder: super::super::sizes::FolderSize,
    width: gpui::Pixels,
) -> impl IntoElement {
    let (text, subtle) = size_text(entry, folder);
    size_box(width)
        .debug_selector(|| format!("size:{}:{text}", entry.name))
        .when(subtle, |d| d.text_color(theme::text_subtle()))
        .child(text)
}

/// The Size column's text, and whether it's dimmed (a folder's size still being computed).
pub(in crate::explorer) fn size_text(
    entry: &Entry,
    folder: super::super::sizes::FolderSize,
) -> (String, bool) {
    use super::super::sizes::FolderSize;
    if entry.is_dir_like() {
        match folder {
            FolderSize::Known { bytes, fresh } => (format_size_column(bytes), !fresh),
            FolderSize::Computing => ("…".to_owned(), true),
            FolderSize::Unknown => (String::new(), false),
        }
    } else {
        (format_size_column(entry.size), false)
    }
}

/// Date column (modified, created) showing `text`, from [`Explorer::date_text`].
pub(crate) fn date_cell(text: SharedString, width: Pixels) -> gpui::Div {
    div()
        .w(width)
        .flex_none()
        // A narrow column cuts the text; it never draws over the next one.
        .truncate()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(text)
}

#[cfg(test)]
mod whole_pc_hit_tests {
    use std::path::{Path, PathBuf};

    use arke_core::{Entry, EntryKind};

    use super::{KnownHere, shown_name};
    use crate::shell::{KnownFolder, Place, PlaceKind};

    /// The hits of a search of the whole PC have no folder in common, and are named by their
    /// whole path: the user's Downloads is still told among them, and a drive has a name.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn hits_named_by_their_whole_path_are_told_too() {
        let hit = |path: &str| Entry::new(path, EntryKind::Dir, 0, None, 0);
        let places = [Place {
            label: "Downloads".into(),
            path: PathBuf::from(r"D:\My files\Downloads"),
            kind: PlaceKind::Folder(KnownFolder::Downloads),
        }];
        let here = KnownHere::new(Path::new(""), &crate::known_places::KnownMap::of(&places));
        assert_eq!(
            here.of(&hit(r"D:\My files\Downloads")),
            Some(KnownFolder::Downloads)
        );
        assert_eq!(here.of(&hit(r"D:\Other\Downloads")), None);
        assert_eq!(shown_name(&hit(r"D:\My files"), true).as_ref(), "My files");
        assert_eq!(shown_name(&hit(r"D:\"), true).as_ref(), r"D:\");
    }
}

#[cfg(test)]
mod icon_image_tests {
    use super::is_system_icon_image;
    use gpui::px;

    #[test]
    fn system_icons_are_told_from_thumbnails_by_the_size_they_were_asked_at() {
        // A 64 px tile icon at 150% is a 96 px picture; the thumbnail beside it is 192.
        assert!(is_system_icon_image(96, 96, px(64.), 1.5));
        assert!(!is_system_icon_image(192, 192, px(64.), 1.5));
        // At 100% the same icon is 64 px.
        assert!(is_system_icon_image(64, 64, px(64.), 1.));
        assert!(!is_system_icon_image(96, 96, px(64.), 1.));
        // The largest icon frame is the limit.
        assert!(is_system_icon_image(256, 256, px(160.), 2.));
        assert!(!is_system_icon_image(-1, -1, px(64.), 1.));
    }

    #[test]
    fn a_portrait_thumbnail_is_no_system_icon() {
        // A 419 by 858 photo decoded to fit a 128 px box is 63 by 128: narrower than the 80 px
        // an icon is asked for at 125%, but taller than it (#1265).
        assert!(!is_system_icon_image(63, 128, px(64.), 1.25));
        // A landscape one was never taken for an icon.
        assert!(!is_system_icon_image(128, 63, px(64.), 1.25));
        // A real icon, a square, still is.
        assert!(is_system_icon_image(80, 80, px(64.), 1.25));
    }
}
