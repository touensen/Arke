// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Design tokens.
//!
//! Two color layers:
//! - **Raw** ([`Palette`]): a few solid colors per theme. Switching theme only swaps this layer.
//! - **Semantic** (the functions below): the only layer components may use. Text, lines and washes are
//!   ink at some opacity, with opacities tuned per theme for contrast targets (noted on [`LIGHT`] / [`DARK`]).
//!
//! Lengths always come from the scales (`S_*` spacing, `H_*` heights, `FS_*` font sizes, `R_*` radii).
//! Literal colors or ad hoc radii outside `theme.rs` are rejected by `tests::ui_code_uses_theme_tokens`.
//!
//! The accent (signal color) is configurable ([`set_accent`]). Any color keeps its hue and chroma and only
//! lightness is adjusted so it stays legible in both light and dark themes ([`accent_for`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use arke_core::filetype::FileKind;
use arke_core::tags::TagColor;
use gpui::{BoxShadow, FontWeight, Hsla, Pixels, Rgba, point, px};

use crate::assets::Icon;

// --- Type ---

/// The UI font Windows 11 uses, the default until [`set_system_fonts`] says otherwise.
const WINDOWS_UI_FONT: &str = "Segoe UI Variable Text";

/// Monospace text in the interface: a host key's fingerprint, a text file's preview, the log in
/// a report. Windows Terminal and Visual Studio install it; DirectWrite falls back to another
/// monospace font where it is missing.
const WINDOWS_MONO_FONT: &str = "Cascadia Mono";

/// The system's UI and monospace fonts, where they aren't Windows' (`None`: Windows' own).
static SYSTEM_FONTS: parking_lot::RwLock<(Option<gpui::SharedString>, Option<gpui::SharedString>)> =
    parking_lot::RwLock::new((None, None));

/// Sets the desktop's UI and monospace fonts, which the defaults follow (Linux reads them from
/// the desktop's settings). `None` keeps Windows' font for that one. Returns whether they changed.
pub fn set_system_fonts(ui: Option<&str>, mono: Option<&str>) -> bool {
    let own = |name: Option<&str>| name.map(|n| gpui::SharedString::from(n.to_owned()));
    let wanted = (own(ui), own(mono));
    let mut fonts = SYSTEM_FONTS.write();
    if *fonts == wanted {
        return false;
    }
    *fonts = wanted;
    drop(fonts);
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// The default UI font: the system's.
pub fn default_ui_font() -> gpui::SharedString {
    SYSTEM_FONTS
        .read()
        .0
        .clone()
        .unwrap_or_else(|| WINDOWS_UI_FONT.into())
}

/// The monospace font: the system's.
pub fn mono_font() -> gpui::SharedString {
    SYSTEM_FONTS
        .read()
        .1
        .clone()
        .unwrap_or_else(|| WINDOWS_MONO_FONT.into())
}

/// User-selected UI font (`None` if unchanged).
static FONT: parking_lot::RwLock<Option<gpui::SharedString>> = parking_lot::RwLock::new(None);

/// UI font.
pub(crate) fn ui_font() -> gpui::SharedString {
    FONT.read().clone().unwrap_or_else(default_ui_font)
}

/// Sets the UI font (empty string means default). Returns whether it changed.
pub fn set_font(name: &str) -> bool {
    let wanted =
        (!name.trim().is_empty()).then(|| gpui::SharedString::from(name.trim().to_owned()));
    let mut font = FONT.write();
    if *font == wanted {
        return false;
    }
    *font = wanted;
    drop(font);
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// OpenType features of the UI font: tabular figures (`tnum`), so every digit is one width and
/// names like "202611" and "202622" end at the same place, as in File Explorer. Segoe UI
/// Variable's default figures are proportional (its "1" is narrower than its "2"); Segoe UI's
/// and Microsoft YaHei UI's are tabular already, and a font without `tnum` ignores it. Built
/// once: text styles clone the shared list.
pub(crate) fn ui_font_features() -> gpui::FontFeatures {
    static FEATURES: OnceLock<gpui::FontFeatures> = OnceLock::new();
    FEATURES
        .get_or_init(|| gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".to_owned(), 1)])))
        .clone()
}

/// Sets the UI font on an element; children inherit it. Characters it lacks fall back to
/// DirectWrite's choice for the UI language (see `win::text_locale`).
pub trait UiFont: gpui::Styled + Sized {
    /// The UI font for this element and its children.
    #[must_use]
    fn ui_font(mut self) -> Self {
        let style = self.text_style();
        style.font_family = Some(ui_font());
        style.font_features = Some(ui_font_features());
        // Left alone at the usual weight, so a part inside emphasized text stays emphasized.
        if fw_text() != FontWeight::NORMAL && style.font_weight.is_none() {
            style.font_weight = Some(fw_text());
        }
        self
    }
}

/// The weight of ordinary text, chosen in Settings (`400` is regular).
static TEXT_WEIGHT: AtomicU32 = AtomicU32::new(400);

/// The heaviest ordinary text may be: past it, emphasized text would be the lighter one.
pub const TEXT_WEIGHT_MAX: u16 = 600;

/// Sets the weight of ordinary text. Returns whether it changed; every window repaints.
pub fn set_text_weight(weight: u16) -> bool {
    let weight = u32::from(weight.clamp(100, TEXT_WEIGHT_MAX));
    if TEXT_WEIGHT.swap(weight, Ordering::Relaxed) == weight {
        return false;
    }
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// The weight of ordinary text: what isn't [`FW_STRONG`].
pub fn fw_text() -> FontWeight {
    FontWeight(TEXT_WEIGHT.load(Ordering::Relaxed) as f32)
}

impl<T: gpui::Styled> UiFont for T {}

/// The UI font at `weight`, for measuring text before layout (the breadcrumbs decide what to
/// collapse from it). `NORMAL` is ordinary text, in the weight chosen for it.
pub fn ui_font_at(weight: FontWeight) -> gpui::Font {
    let weight = if weight == FontWeight::NORMAL {
        fw_text()
    } else {
        weight
    };
    gpui::Font {
        family: ui_font(),
        features: ui_font_features(),
        fallbacks: None,
        weight,
        style: gpui::FontStyle::Normal,
    }
}

/// Background image under the list and its opacity (0-1).
static BACKDROP: parking_lot::RwLock<Option<(std::path::PathBuf, f32)>> =
    parking_lot::RwLock::new(None);

/// The background image under the list and its opacity (0-1), if one is set.
pub fn backdrop() -> Option<(std::path::PathBuf, f32)> {
    BACKDROP.read().clone()
}

/// Sets the background image (`None` for none). Returns whether it changed.
pub fn set_backdrop(image: Option<(std::path::PathBuf, f32)>) -> bool {
    let mut backdrop = BACKDROP.write();
    if *backdrop == image {
        return false;
    }
    *backdrop = image;
    drop(backdrop);
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}
/// The weight of emphasized text: headings, the selected item's name.
pub const FW_STRONG: FontWeight = FontWeight::SEMIBOLD;

// --- Interface scale ---

/// Interface scale in percent (80..=150), applied on top of the Windows DPI scale.
static SCALE_PCT: AtomicU32 = AtomicU32::new(100);

/// The interface scales Settings offers, in percent.
pub const SCALES: [u32; 6] = [80, 90, 100, 110, 125, 150];

/// Sets the interface scale (percent). Returns whether it changed; every window repaints.
pub fn set_scale(pct: u32) -> bool {
    let pct = pct.clamp(SCALES[0], SCALES[SCALES.len() - 1]);
    if SCALE_PCT.swap(pct, Ordering::Relaxed) == pct {
        return false;
    }
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// The interface scale, in percent.
pub fn scale_pct() -> u32 {
    SCALE_PCT.load(Ordering::Relaxed)
}

/// A size in logical pixels at 100%, multiplied by the interface scale.
pub fn scaled_px(base: f32) -> Pixels {
    px(base * scale_pct() as f32 / 100.)
}

macro_rules! scaled {
    ($name:ident, $base:expr) => {
        #[doc = concat!(stringify!($base), " px at 100%, at the current scale.")]
        #[inline]
        pub fn $name() -> Pixels {
            scaled_px($base)
        }
    };
}

// --- Text size ---

/// Text size in percent, on top of the interface scale: the text alone (#329, #1413).
static TEXT_PCT: AtomicU32 = AtomicU32::new(100);

/// The text sizes Settings offers, in percent.
pub const TEXT_SIZES: [u32; 7] = [90, 100, 110, 125, 150, 175, 200];

/// The largest text size: the end of Windows' own slider.
const TEXT_SIZE_MAX: u32 = 225;

/// The text size chosen in Settings, in percent; 0 follows the system's.
static CHOSEN_TEXT_PCT: AtomicU32 = AtomicU32::new(0);

/// The system's own text size, in percent.
static SYSTEM_TEXT_PCT: AtomicU32 = AtomicU32::new(100);

/// Sets the text size (percent; `None` follows the system's). Returns whether the text's size
/// changed; every window repaints.
pub fn set_text_size(chosen: Option<u32>) -> bool {
    CHOSEN_TEXT_PCT.store(chosen.unwrap_or(0), Ordering::Relaxed);
    settle_text_size()
}

/// The text size the system says ([`set_text_size`] may override it).
pub fn set_system_text_size(pct: u32) -> bool {
    SYSTEM_TEXT_PCT.store(pct, Ordering::Relaxed);
    settle_text_size()
}

/// The system's own text size, in percent.
pub fn system_text_size_pct() -> u32 {
    SYSTEM_TEXT_PCT.load(Ordering::Relaxed)
}

fn settle_text_size() -> bool {
    let pct = match CHOSEN_TEXT_PCT.load(Ordering::Relaxed) {
        0 => SYSTEM_TEXT_PCT.load(Ordering::Relaxed),
        chosen => chosen,
    }
    .clamp(TEXT_SIZES[0], TEXT_SIZE_MAX);
    if TEXT_PCT.swap(pct, Ordering::Relaxed) == pct {
        return false;
    }
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// The text size, in percent.
pub fn text_size_pct() -> u32 {
    TEXT_PCT.load(Ordering::Relaxed)
}

/// How much larger than 100% the text is; 1 for smaller text, which needs no less room than now
/// (the density is what packs rows closer).
fn text_growth() -> f32 {
    (text_size_pct() as f32 / 100.).max(1.)
}

/// A font size: at the interface scale and the text size.
fn font_px(base: f32) -> Pixels {
    scaled_px(base * text_size_pct() as f32 / 100.)
}

/// A height at 100% for a box holding `lines` lines of text of `size`: with larger text it grows
/// by what the lines do, so the space around them stays and nothing is cut off.
pub fn height_for_text(base: f32, lines: f32, size: f32) -> Pixels {
    scaled_px((text_growth() - 1.).mul_add(lines * size * LH_TIGHT, base))
}

/// A width at 100% for text (a column, a label): it grows with the text.
pub fn width_for_text(base: f32) -> Pixels {
    scaled_px(base * text_growth())
}

macro_rules! font_size {
    ($name:ident, $base:expr) => {
        #[doc = concat!(stringify!($base), " px at 100%, at the current scale and text size.")]
        #[inline]
        pub fn $name() -> Pixels {
            font_px($base)
        }
    };
}

/// The height of a box with one line of text in it.
macro_rules! line_box {
    ($name:ident, $base:expr) => {
        #[doc = concat!(stringify!($base), " px at 100%, at the current scale, and taller for larger text.")]
        #[inline]
        pub fn $name() -> Pixels {
            height_for_text($base, 1., 14.)
        }
    };
}

/// The width of what holds text.
macro_rules! text_width {
    ($name:ident, $base:expr) => {
        #[doc = concat!(stringify!($base), " px at 100%, at the current scale, and wider for larger text.")]
        #[inline]
        pub fn $name() -> Pixels {
            width_for_text($base)
        }
    };
}

// Tiny marks beside other text only (a menu button's access key, counts and sort numbers);
// everything else reads at 12 px or more, key labels too (`components::Keycap`).
font_size!(fs_11, 11.);
// Secondary text: dates, types, sizes, captions, hints; a panel's labels.
font_size!(fs_12, 12.);
// Dense body: card headings, Properties' labels, the corner cards' text.
font_size!(fs_13, 13.);
// Body: list names, menu items, sidebar items, a nav group's heading, settings rows, dialog text
// (WinUI's body size).
font_size!(fs_14, 14.);
// A dialog's title and a page's section headings, semibold.
font_size!(fs_15, 15.);
// A window's or a hero's title (Properties, About), semibold.
font_size!(fs_20, 20.);
// Page titles (Home, Settings), semibold.
font_size!(fs_24, 24.);
// The title of a page that fills the window (the highlights after an update), semibold.
font_size!(fs_30, 30.);

// --- Spacing and heights (multiples of 4) ---

scaled!(s_2, 2.);
scaled!(s_4, 4.);
scaled!(s_6, 6.);
scaled!(s_8, 8.);
scaled!(s_12, 12.);
scaled!(s_16, 16.);
scaled!(s_20, 20.);
scaled!(s_24, 24.);
// Max tooltip width; longer text wraps.
text_width!(tooltip_max_w, 360.);
scaled!(s_32, 32.);

// List row height (standard density).
line_box!(h_row, 32.);
// List row height in compact density: File Explorer's compact view (21 px at 100%, #438). The
// row is the pointer target, as in Explorer; the rename box shrinks to fit it (`LH_TIGHT`).
line_box!(h_row_compact, 21.);
// Rows a little tighter than standard: split panes (half width), pinned tabs and the column
// view's parent column, outside compact density.
line_box!(h_row_tight, 28.);
// List row height (comfortable).
line_box!(h_row_comfortable, 40.);

/// Sidebar rows (folders, places, tabs, the Shelf, Home and Settings): compact rows in compact
/// density (#438), the standard height otherwise. Section headings keep [`h_row`].
pub fn h_row_side() -> Pixels {
    height_for_text(for_room(24., 32., 32.), 1., 14.)
}

/// The strip between two sidebar sections, a hairline across its middle: a little more room
/// between the groups as the density opens up.
pub fn side_rule_h() -> Pixels {
    by_room(5., 9., 13.)
}
// Controls: buttons, inputs.
line_box!(h_ctl, 32.);
// Small controls: context bar actions.
line_box!(h_ctl_sm, 26.);
// Extra-small controls: subtle (ghost) buttons, 24 px icon buttons.
line_box!(h_ctl_xs, 24.);
// Controls inside popovers: segments, filter buttons, menu rows.
line_box!(h_ctl_md, 30.);
// Frame top bar.
line_box!(h_bar, 48.);
// Context bar.
line_box!(h_ctx, 44.);
// Column header row.
line_box!(h_header, 30.);

// Sidebar width, including the left margin.
pub(crate) const SIDEBAR_W_BASE: f32 = 248.;
pub(crate) const SIDEBAR_MIN: f32 = 180.;
pub(crate) const SIDEBAR_MAX: f32 = 420.;

static SIDEBAR_BASE: AtomicU32 = AtomicU32::new(0);

/// Sets the dragged sidebar width (at 100%); 0 is the default. Returns whether it changed.
pub fn set_sidebar_base(base: f32) -> bool {
    let bits = if base <= 0. {
        0
    } else {
        base.clamp(SIDEBAR_MIN, SIDEBAR_MAX).to_bits()
    };
    if SIDEBAR_BASE.swap(bits, Ordering::Relaxed) == bits {
        return false;
    }
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// The dragged sidebar width at 100% (0 when it is the default).
pub fn sidebar_base() -> f32 {
    f32::from_bits(SIDEBAR_BASE.load(Ordering::Relaxed))
}

/// Full sidebar width, including the left margin.
pub fn sidebar_full_width() -> Pixels {
    let bits = SIDEBAR_BASE.load(Ordering::Relaxed);
    scaled_px(if bits == 0 {
        SIDEBAR_W_BASE
    } else {
        f32::from_bits(bits)
    })
}
// Width of the collapsed sidebar: a column of icons (#91), whose buttons are as wide as a row is
// high.
line_box!(rail_w, 52.);

/// Where (at 100%) a drag of the sidebar's edge collapses it to its column of icons, and a drag
/// of the column's edge expands it again (#772): halfway between the column ([`rail_w`], 52) and
/// the narrowest sidebar, so neither is reached by a small slip, as Files' sidebar snaps to its
/// compact pane.
pub const SIDEBAR_COLLAPSE_BELOW: f32 = f32::midpoint(52., SIDEBAR_MIN);

// --- Gaps around the paper (#429) ---

/// How much room the frame leaves around the paper: 0 compact, 1 standard, 2 comfortable. Follows
/// the density setting.
static ROOM: AtomicU32 = AtomicU32::new(1);

/// How tightly rows and the frame are packed (Settings › Appearance › Density).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    /// Shorter rows, less room around the paper.
    Compact,
    /// The default.
    #[default]
    Standard,
    /// Taller rows, more room around the paper.
    Comfortable,
}

/// Sets the room around the paper from the density setting. Returns whether it changed; windows
/// must repaint if so.
pub fn set_density(density: Density) -> bool {
    let room = match density {
        Density::Compact => 0,
        Density::Standard => 1,
        Density::Comfortable => 2,
    };
    if ROOM.swap(room, Ordering::Relaxed) == room {
        return false;
    }
    LOOK.fetch_add(1, Ordering::Relaxed);
    true
}

/// The value (at 100%) for the current density.
fn by_room(compact: f32, standard: f32, comfortable: f32) -> Pixels {
    scaled_px(for_room(compact, standard, comfortable))
}

/// [`by_room`] before the interface scale.
fn for_room(compact: f32, standard: f32, comfortable: f32) -> f32 {
    match ROOM.load(Ordering::Relaxed) {
        0 => compact,
        2 => comfortable,
        _ => standard,
    }
}

/// Space between the paper and the window's right and bottom edges, between the two papers of a
/// split tab and before its shared preview. About what Edge leaves around its page; the same
/// when maximized or snapped, as in Edge.
pub fn paper_gap() -> Pixels {
    by_room(2., 4., 8.)
}

/// The paper's corner radius. It shrinks with [`paper_gap`] so the paper's corner keeps close to
/// the window's own (8 px) corner; a large radius in a thin gap looks loose.
pub fn r_paper() -> Pixels {
    by_room(6., 8., 12.)
}

// --- The file list's insets (#448) ---

/// Space between the paper's left edge (the sidebar or the split divider) and the list's rows,
/// their highlight and the column header: about File Explorer's (15 px at standard spacing), so a
/// marquee started beside the sidebar starts in empty space rather than on a file.
pub fn list_inset() -> Pixels {
    by_room(12., 16., 20.)
}

/// How far a list row's highlight (selection, hover, cursor ring, drop target) stays inside the
/// row at its top and bottom, so neighbouring highlighted rows show a gap, as in File Explorer
/// (2 px there). The whole row is still the pointer target. A compact row (21 px) keeps 1 px: 2 px
/// would leave a 17 px highlight, shorter than the name's line.
pub fn row_wash_inset() -> Pixels {
    by_room(1., 2., 2.)
}

/// Corner radius of a list row's highlight. A compact row's highlight (19 px) takes a smaller one
/// so its sides keep some straight edge, as a standard row's do.
pub fn r_row() -> Pixels {
    by_room(6., 8., 8.)
}

// --- The photo wall (#289) ---

/// Space between the pictures of the photo wall, across and down: narrow, so the pictures make one
/// surface (Windows Photos and Google Photos keep 2 to 4 px), opening up a little with the density.
pub fn photo_gap() -> Pixels {
    by_room(2., 4., 6.)
}

/// Corner radius of a picture on the photo wall: small enough that a narrow gap still reads as a
/// seam, not as rounded cards.
pub fn r_photo() -> Pixels {
    by_room(3., 4., 6.)
}

/// Height of the photo wall's timeline bar (the month shown and the years to jump to).
pub fn h_photo_timeline() -> Pixels {
    height_for_text(for_room(34., 40., 44.), 1., 14.)
}

static SIDEBAR_COLLAPSED: AtomicBool = AtomicBool::new(false);

/// Collapses or expands the sidebar. Returns whether it changed; windows must repaint if so.
pub fn set_sidebar_collapsed(collapsed: bool) -> bool {
    let changed = SIDEBAR_COLLAPSED.swap(collapsed, Ordering::Relaxed) != collapsed;
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Whether the sidebar is collapsed to its rail, by the user or for want of room in the window
/// being drawn ([`set_sidebar_squeezed`]).
pub fn sidebar_collapsed() -> bool {
    SIDEBAR_COLLAPSED.load(Ordering::Relaxed) || sidebar_squeezed()
}

/// Width (at 100%) from which a window always has room for the full sidebar.
const SIDEBAR_FITS_FROM: f32 = 720.;

static SIDEBAR_SQUEEZED: AtomicBool = AtomicBool::new(false);

/// Whether a window `width` wide is too narrow for the full sidebar (#480): it would leave the
/// folder less than the default sidebar leaves it in a window [`SIDEBAR_FITS_FROM`] wide.
pub fn squeezes_sidebar(width: Pixels) -> bool {
    width < scaled_px(SIDEBAR_FITS_FROM)
        && width - sidebar_full_width() < scaled_px(SIDEBAR_FITS_FROM - SIDEBAR_W_BASE)
}

/// Shows the sidebar as its rail while the window being drawn, or handling an event, has no room
/// for all of it. Each window says so for itself, and the setting isn't touched.
pub fn set_sidebar_squeezed(squeezed: bool) {
    SIDEBAR_SQUEEZED.store(squeezed, Ordering::Relaxed);
}

/// Whether the sidebar is its rail only because the window has no room for all of it.
pub fn sidebar_squeezed() -> bool {
    SIDEBAR_SQUEEZED.load(Ordering::Relaxed)
}

static SIDEBAR_GONE: AtomicBool = AtomicBool::new(false);

/// The sidebar has nothing to show (the tabs on top and every section hidden): its column isn't
/// drawn. Returns whether it changed; windows must repaint if so.
pub fn set_sidebar_gone(gone: bool) -> bool {
    let changed = SIDEBAR_GONE.swap(gone, Ordering::Relaxed) != gone;
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Whether the sidebar's column isn't drawn, having nothing to show.
pub fn sidebar_gone() -> bool {
    SIDEBAR_GONE.load(Ordering::Relaxed)
}

/// The sidebar's width now: full, the column of icons, or when it has nothing to show the
/// [`paper_gap`] the window leaves before the paper there instead, as on the right.
pub fn sidebar_width() -> Pixels {
    if sidebar_gone() {
        paper_gap()
    } else if sidebar_collapsed() {
        rail_w()
    } else {
        sidebar_full_width()
    }
}
// Search options panel below the filter box (scope, filters, contents): wide enough for every
// control on one line in each language.
text_width!(search_panel_w, 456.);
// Widest value shown on a filter button (a long hand-typed term is cut off).
text_width!(filter_value_max_w, 180.);
// Narrowest filter menu in the search panel.
text_width!(filter_menu_w, 208.);
// The Name column's automatic width, until the user sizes it: what the other columns leave in
// the pane, but at least `col_name()` and at most `col_name_max()` (see `explorer/layout.rs`).
text_width!(col_name, 240.);
text_width!(col_name_max, 480.);
text_width!(col_modified, 140.);
text_width!(col_type, 130.);
text_width!(col_size, 84.);
text_width!(col_extension, 72.);
text_width!(col_attributes, 64.);
text_width!(col_permissions, 90.);
text_width!(col_link_target, 240.);
text_width!(col_dimensions, 110.);
text_width!(col_length, 84.);
text_width!(col_bitrate, 96.);
text_width!(col_packed, 112.);
text_width!(col_ratio, 64.);
text_width!(col_location, 260.);
/// One icon size of the grid: cell size, the area a thumbnail fills, and the kind icon drawn when
/// there is no thumbnail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    /// Cell width.
    pub w: Pixels,
    /// Cell height.
    pub h: Pixels,
    /// The square a thumbnail fills.
    pub image: Pixels,
    /// The kind icon's size.
    pub icon: Pixels,
}

// Height is the image area plus two lines of 12 px file name plus padding (52); both lines must
// fit. Width leaves the name 28 px more than the image, with a floor so short names still fit.
/// Small icons.
pub const TILE_SMALL: Tile = Tile {
    w: px(84.),
    h: px(100.),
    image: px(48.),
    icon: px(40.),
};
/// Medium icons.
pub const TILE_MEDIUM: Tile = Tile {
    w: px(96.),
    h: px(116.),
    image: px(64.),
    icon: px(48.),
};
/// Large icons (the default).
pub const TILE_LARGE: Tile = Tile {
    w: px(116.),
    h: px(140.),
    image: px(88.),
    icon: px(80.),
};
/// Extra large icons.
pub const TILE_XL: Tile = Tile {
    w: px(220.),
    h: px(244.),
    image: px(192.),
    icon: px(128.),
};
/// The largest icons, past extra large (slider or Ctrl+wheel only).
pub const TILE_LARGEST: Tile = Tile {
    w: px(284.),
    h: px(308.),
    image: px(256.),
    icon: px(160.),
};
// Details view tree: indent per nesting level and the expand chevron's box.
scaled!(tree_indent, 18.);
scaled!(tree_chevron, 16.);
// Quick Look card: the largest it grows on big screens, and the smallest gap it keeps to the
// window edges (it otherwise takes a share of the window, see `explorer/preview.rs`).
scaled!(ql_max_w, 1280.);
scaled!(ql_max_h, 960.);
scaled!(ql_margin, 24.);
// Comfortable reading width for documents (Quick Look's Markdown).
scaled!(read_w, 760.);
// Quick Look's empty states: the kind icon, large.
scaled!(icon_hero, 96.);
// Title icons (the preview pane's folder name, Quick Look's title bar).
scaled!(icon_lg, 20.);
// Icons.
scaled!(icon, 16.);
scaled!(icon_sm, 12.);

// --- Radii: outer - padding = inner ---

// Controls up to 24 px (subtle buttons, small icon buttons, chips), badges, keycaps, thumbnails.
scaled!(r_4, 4.);
// Controls from 26 to 32 px (buttons, text boxes), rows, menu rows, cards.
scaled!(r_8, 8.);
// Floating surfaces: menus, dropdown lists, flyouts, dialogs, toasts.
scaled!(r_12, 12.);
/// Pills, progress bars.
pub const R_FULL: Pixels = px(999.);
/// Line height (relative to the font size) for text in a box shorter than the default line
/// (1.618): the rename box in a compact row. Still above the UI fonts' ascent plus descent
/// (about 1.33 for Segoe UI and the CJK fallbacks), so nothing is cut off.
pub const LH_TIGHT: f32 = 1.35;

// --- Surfaces' sizes ---

// A dialog that asks a question or for one thing (a confirmation, a password).
text_width!(dialog_w, 420.);
// A dialog with a form or a list (signing in to a server, the workspaces, removing Arke).
text_width!(dialog_w_wide, 520.);

/// The room around a dialog's content; its button bar's space above ([`s_8`]) and the dialog's
/// gap add up to it.
pub fn dialog_pad() -> Pixels {
    s_20()
}

/// Between the parts of a dialog (title, message, fields, buttons).
pub fn dialog_gap() -> Pixels {
    s_12()
}

// The narrowest a menu or a dropdown's list gets.
text_width!(menu_min_w, 240.);

/// How far a menu's or a dropdown list's rows sit in from its sides, and its padding above the
/// first row and below the last: the panel's [`r_12`] less this is the rows' [`r_8`].
pub fn menu_inset() -> Pixels {
    s_4()
}

/// Between a control and its tooltip below it (buttons in a horizontal bar).
pub fn tooltip_gap() -> Pixels {
    s_8()
}

/// How far below the pointer a tooltip at the pointer starts: the height of the standard arrow
/// pointer, which Arke's interface scale doesn't change.
pub const POINTER_CLEARANCE: Pixels = px(20.);

// An empty list's or panel's icon (an empty folder, nothing found), drawn in `text_subtle`.
scaled!(icon_empty, 32.);

// --- Type roles ---
//
// What a text is, rather than its size: a heading or a caption takes its role, so the same role
// reads the same on every page. Each sets the size, the weight and the color on the caller's
// element.

/// A page's title (Home, Settings, What's new): 24 px semibold.
pub fn type_page_title<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_24())
        .font_weight(FW_STRONG)
        .text_color(text())
}

/// A window's or a hero's title (Properties, About's "Arke"): 20 px semibold.
pub fn type_window_title<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_20())
        .font_weight(FW_STRONG)
        .text_color(text())
}

/// A dialog's title: 15 px semibold.
pub fn type_dialog_title<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_15())
        .font_weight(FW_STRONG)
        .text_color(text())
}

/// A heading over a page's sections (Home's groups): 15 px semibold, the text color.
pub fn type_page_section<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_15())
        .font_weight(FW_STRONG)
        .text_color(text())
}

/// A group's heading in navigation (the sidebar's sections, the list's group headers): 14 px
/// semibold, the text color.
pub fn type_nav_group<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_14())
        .font_weight(FW_STRONG)
        .text_color(text())
}

/// A heading over a card (Settings, Properties): 13 px semibold, muted.
pub fn type_card_heading<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_13())
        .font_weight(FW_STRONG)
        .text_color(text_muted())
}

/// A label over a part of a panel or a dialog (the search panel's sections, the onboarding's
/// steps, the saved workspaces): 12 px semibold, muted.
pub fn type_panel_label<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_12())
        .font_weight(FW_STRONG)
        .text_color(text_muted())
}

/// Dense body text: 13 px (Properties' labels, the corner cards' text, a report's check rows).
pub fn type_dense<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_13())
}

/// A caption or a hint under something: 12 px, subtle.
pub fn type_caption<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_12()).text_color(text_subtle())
}

/// A detail beside something (a date, a size, where a menu row's folder is): 12 px, muted.
pub fn type_detail<E: gpui::Styled>(el: E) -> E {
    el.text_size(fs_12()).text_color(text_muted())
}

/// Monospace text in the interface ([`mono_font`]): 12 px.
pub fn type_mono<E: gpui::Styled>(el: E) -> E {
    el.font_family(mono_font()).text_size(fs_12())
}

// --- Raw layer ---

pub(crate) struct Palette {
    ground: Rgba,
    surface: Rgba,
    overlay: Rgba,
    ink: Rgba,
    signal: Rgba,
    danger: Rgba,
    /// Error InfoBar background (WinUI's critical severity fill): soft, so text stays in `ink`
    /// and only the icon carries the danger color.
    danger_surface: Rgba,
    /// Green check for cloud files available on this device (green, as in Windows Explorer).
    synced: Rgba,
    /// Folder compare: an item only one side has (blue, like an added line in a diff).
    diff_unique: Rgba,
    /// Folder compare: an item both sides have in different versions (amber).
    diff_changed: Rgba,
    on_signal: Rgba,
    veil: Rgba,
    /// Fraction of the signal color mixed into the frame.
    frame_tint: f32,
    a_muted: f32,
    a_subtle: f32,
    a_disabled: f32,
    a_line: f32,
    a_line_strong: f32,
    a_wash: f32,
    a_wash_strong: f32,
    a_signal_wash: f32,
    /// The accent over the selected rows of a list that has the keyboard ([`list_selection`]).
    a_selected: f32,
    /// Ink over the paper for a filled control that can't be used ([`fill_disabled`]).
    a_fill_disabled: f32,
    /// OKLCH lightness and chroma for file type colors.
    kind_l: f32,
    kind_c: f32,
}

const fn hex(v: u32) -> Rgba {
    Rgba {
        r: ((v >> 16) & 0xff) as f32 / 255.,
        g: ((v >> 8) & 0xff) as f32 / 255.,
        b: (v & 0xff) as f32 / 255.,
        a: 1.,
    }
}

/// Light. Contrast on surface/ground: muted 8.4/7.8, subtle 5.0/4.8, signal 5.0/4.7.
pub(crate) const LIGHT: Palette = Palette {
    ground: hex(0xf3f3f3),
    surface: hex(0xfbfbfb),
    overlay: hex(0xffffff),
    ink: hex(0x1b1b1b),
    // A clean orange (Tailwind orange-700) rather than the old brick #b9491f, which read brown
    // next to the gray frame.
    signal: hex(0xc2410c),
    danger: hex(0xc4314b),
    danger_surface: hex(0xfde7e9),
    synced: hex(0x107c10),
    diff_unique: hex(0x0a5aa4),
    diff_changed: hex(0x875000),
    on_signal: hex(0xffffff),
    veil: hex(0x141414),
    frame_tint: 0.,
    a_muted: 0.78,
    a_subtle: 0.63,
    a_disabled: 0.36,
    a_line: 0.10,
    a_line_strong: 0.22,
    a_wash: 0.045,
    a_wash_strong: 0.08,
    a_signal_wash: 0.12,
    a_selected: 0.12,
    a_fill_disabled: 0.12,
    kind_l: 0.60,
    kind_c: 0.15,
};

/// Dark: a near-black ground with small steps up for paper and floating layers, and text well
/// below white (like Linear), so the window stays calm and only what matters is bright. The text
/// roles still meet their targets. Contrast on surface/ground: muted 7.2/7.6, subtle 4.6/4.8,
/// signal 7.8/8.4.
pub(crate) const DARK: Palette = Palette {
    ground: hex(0x101012),
    surface: hex(0x18191b),
    // Floating layers sit clearly above the paper.
    overlay: hex(0x222326),
    ink: hex(0xcdd0d5),
    // Tailwind orange-400: saturated orange, not salmon.
    signal: hex(0xfb923c),
    danger: hex(0xf07a8c),
    danger_surface: hex(0x331e20),
    synced: hex(0x6ccb5f),
    diff_unique: hex(0x60cdff),
    diff_changed: hex(0xf2c661),
    on_signal: hex(0x1a0f0a),
    veil: hex(0x000000),
    frame_tint: 0.,
    a_muted: 0.77,
    a_subtle: 0.58,
    a_disabled: 0.34,
    a_line: 0.08,
    a_line_strong: 0.16,
    a_wash: 0.045,
    a_wash_strong: 0.08,
    // The signal is bright, so its wash stays low (text on it stays above 9.5:1).
    a_signal_wash: 0.10,
    // Twice the wash: at 0.10 a selected row was hard to find on the dark paper (#1308).
    a_selected: 0.20,
    a_fill_disabled: 0.10,
    kind_l: 0.74,
    kind_c: 0.12,
};

/// Dark, gray: the dark theme of Arke 0.4 and earlier, a softer gray with white text, kept for
/// those who prefer it. Contrast on surface/ground: muted 7.6/8.1, subtle 4.8/5.0, signal 6.6/7.5.
pub(crate) const GRAY: Palette = Palette {
    ground: hex(0x1c1c1c),
    surface: hex(0x272727),
    // Floating layers sit clearly above the paper (#272727); at #2c2c2c menus melted into it.
    overlay: hex(0x353535),
    ink: hex(0xf3f3f3),
    danger_surface: hex(0x442726),
    a_muted: 0.70,
    a_subtle: 0.52,
    a_disabled: 0.32,
    a_line: 0.09,
    a_line_strong: 0.20,
    a_wash: 0.05,
    a_wash_strong: 0.09,
    a_signal_wash: 0.15,
    a_selected: 0.20,
    a_fill_disabled: 0.11,
    ..DARK
};

/// Dark, pure black (#2402): the window is #000000 throughout, which an OLED panel shows by
/// turning its pixels off. Menus, dialogs and the like stay a step above it, and lines, washes
/// and the selection are stronger, as black gives them less to stand on.
pub(crate) const PURE: Palette = Palette {
    ground: hex(0x000000),
    surface: hex(0x000000),
    overlay: hex(0x1a1b1e),
    a_line: 0.13,
    a_line_strong: 0.21,
    a_wash: 0.07,
    a_wash_strong: 0.11,
    a_signal_wash: 0.14,
    a_selected: 0.25,
    a_fill_disabled: 0.14,
    ..DARK
};

/// Which dark theme is used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DarkStyle {
    /// Near-black ([`DARK`]).
    #[default]
    Black,
    /// The gray of Arke 0.4 ([`GRAY`]).
    Gray,
    /// #000000 ([`PURE`]). Nothing may lighten it, so while it shows there is no material and no
    /// background tint, and the frame is the paper's color.
    Pure,
}

impl DarkStyle {
    const fn palette(self) -> &'static Palette {
        match self {
            Self::Black => &DARK,
            Self::Gray => &GRAY,
            Self::Pure => &PURE,
        }
    }
}

/// What differs between the dark styles besides the palette.
struct DarkShade {
    /// Base of the translucent paper under Mica.
    mica_paper: u32,
    /// How much of the frame color lies over Mica (untinted).
    frame_over_mica: f32,
    /// Neutral selection strength.
    selection: f32,
}

const BLACK_SHADE: DarkShade = DarkShade {
    mica_paper: 0x001e_1f22,
    // Half, so the near-black ground still reads through the material.
    frame_over_mica: 0.5,
    selection: 0.11,
};
const GRAY_SHADE: DarkShade = DarkShade {
    mica_paper: 0x003a_3a3a,
    frame_over_mica: 0.35,
    selection: 0.13,
};
const PURE_SHADE: DarkShade = DarkShade {
    // Never over a material ([`mica`]).
    mica_paper: 0x0000_0000,
    frame_over_mica: 1.,
    selection: 0.15,
};

static IS_DARK: AtomicBool = AtomicBool::new(false);
/// The dark theme's [`DarkStyle`], as its number.
static DARK_STYLE: AtomicU8 = AtomicU8::new(DarkStyle::Black as u8);
static MICA: AtomicBool = AtomicBool::new(false);
/// The backdrop is Acrylic rather than Mica (only counts while [`MICA`] is on).
static ACRYLIC: AtomicBool = AtomicBool::new(false);
/// The frame (sidebar, top bar) takes the paper's color, as the file list (#576).
static FRAME_PAPER: AtomicBool = AtomicBool::new(false);
/// The light theme's paper (the file list, the preview) is opaque white, whatever the material.
static WHITE_PAPER: AtomicBool = AtomicBool::new(false);
/// Bumped on every mode or accent change. Each window remembers the version it drew and repaints fully on mismatch.
static LOOK: AtomicU32 = AtomicU32::new(0);

/// Another display preference changed (list columns, date format, ...); all windows must repaint.
pub fn touch() {
    LOOK.fetch_add(1, Ordering::Relaxed);
}

/// Current look version (mode, accent).
pub fn look() -> u32 {
    LOOK.load(Ordering::Relaxed)
}

// --- Accent ---

/// No custom accent; use the theme's Arke orange.
const NO_ACCENT: u32 = u32::MAX;
/// Custom accent: light theme signal and its text color, then dark theme signal and its text color (0xRRGGBB).
static ACCENT: [AtomicU32; 4] = [
    AtomicU32::new(NO_ACCENT),
    AtomicU32::new(NO_ACCENT),
    AtomicU32::new(NO_ACCENT),
    AtomicU32::new(NO_ACCENT),
];

/// Wash strength of the custom accent (light, dark theme) as `f32` bits; `NO_ACCENT` means the
/// palette's own.
static ACCENT_WASH: [AtomicU32; 2] = [AtomicU32::new(NO_ACCENT), AtomicU32::new(NO_ACCENT)];

/// [`ACCENT_WASH`] for the selected rows of a list ([`Palette::a_selected`]).
static ACCENT_SELECTED: [AtomicU32; 2] = [AtomicU32::new(NO_ACCENT), AtomicU32::new(NO_ACCENT)];

/// Minimum contrast of the signal color against the background when used for text or icons.
const ACCENT_CONTRAST: f32 = 4.5;
/// Max OKLCH lightness of the dark theme signal; brighter and text on the wash drops below 10:1.
const ACCENT_DARK_MAX_L: f32 = 0.75;

/// Settings page swatches (besides Arke orange). Names are locale key suffixes.
pub const ACCENT_PRESETS: [(&str, u32); 9] = [
    ("blue", 0x0078d4),
    ("indigo", 0x5b5fc7),
    ("purple", 0x8e4ec6),
    ("pink", 0xd6338a),
    ("red", 0xd13438),
    ("amber", 0xc27c0e),
    ("green", 0x2e8b3a),
    ("teal", 0x0e8a8a),
    ("graphite", 0x69797e),
];

/// Color of one hue strip cell (`hue` is the OKLCH angle).
pub fn accent_from_hue(hue: f32) -> u32 {
    pack(in_gamut(0.62, 0.16, hue))
}

/// Sets the accent (`None` restores Arke orange). Returns whether it changed; windows must repaint if so.
pub fn set_accent(color: Option<u32>) -> bool {
    let values = match color {
        None => [NO_ACCENT; 4],
        Some(rgb) => {
            let color = hex(rgb & 0x00ff_ffff);
            let (light, on_light) = accent_for(color, &LIGHT);
            let (dark, on_dark) = accent_for(color, dark_palette());
            [pack(light), pack(on_light), pack(dark), pack(on_dark)]
        }
    };
    let strengths = |of: fn(&Palette) -> f32| match color {
        None => [NO_ACCENT; 2],
        Some(_) => [(values[0], &LIGHT), (values[2], dark_palette())]
            .map(|(signal, palette)| wash_strength(hex(signal), palette, of(palette)).to_bits()),
    };
    for (slots, of) in [
        (&ACCENT_WASH, (|p| p.a_signal_wash) as fn(&Palette) -> f32),
        (&ACCENT_SELECTED, |p| p.a_selected),
    ] {
        for (slot, value) in slots.iter().zip(strengths(of)) {
            slot.store(value, Ordering::Relaxed);
        }
    }
    let mut changed = false;
    for (slot, value) in ACCENT.iter().zip(values) {
        changed |= slot.swap(value, Ordering::Relaxed) != value;
    }
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Default accent (Arke orange) as it appears in the light theme, for the settings swatches and hex input.
pub const ARKE_ACCENT: u32 = 0x00c2_410c;

/// Signal color actually used for `color` in the current theme. Swatches use it so they match the result.
pub fn accent_preview(color: u32) -> Rgba {
    accent_for(hex(color & 0x00ff_ffff), p()).0
}

/// Default accent (Arke orange) in the current theme.
pub fn accent_default() -> Rgba {
    p().signal
}

/// Turns a user color into this theme's signal color plus the text color drawn on it.
///
/// Hue and chroma are kept; only lightness moves (darker in light theme, lighter in dark theme) until it reaches
/// [`ACCENT_CONTRAST`] against both paper and frame, and the text on it does against it (on pure
/// black a color can pass the first and be too dark for dark text, too light for white). Colors
/// that already pass are left unchanged.
fn accent_for(color: Rgba, palette: &Palette) -> (Rgba, Rgba) {
    let (l, c, h) = to_oklch(color);
    let dark_theme = luminance(palette.surface) < 0.2;
    // Text on it: white or a very dark shade of the same hue, whichever contrasts more.
    let white = hex(0xffffff);
    let deep = in_gamut(0.17, 0.02, h);
    let clear_enough = |candidate: Rgba| {
        contrast(candidate, palette.surface) >= ACCENT_CONTRAST
            && contrast(candidate, palette.ground) >= ACCENT_CONTRAST
            && contrast(white, candidate).max(contrast(deep, candidate)) >= ACCENT_CONTRAST
    };
    let mut signal = Rgba { a: 1., ..color };
    let too_bright = dark_theme && l > ACCENT_DARK_MAX_L;
    if too_bright || !clear_enough(signal) {
        // Step toward legibility and stop at the first passing lightness, the closest to the original.
        let mut lightness = if too_bright {
            ACCENT_DARK_MAX_L
        } else {
            l.clamp(0.06, 0.97)
        };
        let step = if dark_theme { 0.005 } else { -0.005 };
        loop {
            signal = in_gamut(lightness, c, h);
            if clear_enough(signal) || !(0.05..=0.98).contains(&lightness) {
                break;
            }
            lightness += step;
        }
    }
    let on = if contrast(white, signal) >= contrast(deep, signal) {
        white
    } else {
        deep
    };
    (signal, on)
}

fn pack(c: Rgba) -> u32 {
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    (channel(c.r) << 16) | (channel(c.g) << 8) | channel(c.b)
}

/// How strongly `signal` washes selected rows so they stand out from the paper as much as with Arke
/// orange: a fixed alpha leaves dark accents (blue, red) fainter than light ones (orange, amber).
/// Same contrast against the paper also means text on the wash reads the same. `arke` is the
/// strength Arke orange has there.
fn wash_strength(signal: Rgba, palette: &Palette, arke: f32) -> f32 {
    let target = contrast(mix(palette.surface, palette.signal, arke), palette.surface);
    let (mut low, mut high) = (arke * 0.5, arke * 2.);
    for _ in 0..16 {
        let mid = f32::midpoint(low, high);
        if contrast(mix(palette.surface, signal, mid), palette.surface) < target {
            low = mid;
        } else {
            high = mid;
        }
    }
    high
}

/// Custom accent for the current theme (`None` if not set). `which`: 0 is the signal, 1 the text on it.
fn accent(which: usize) -> Option<Rgba> {
    let slot = if is_dark() { 2 } else { 0 } + which;
    let value = ACCENT[slot].load(Ordering::Relaxed);
    (value != NO_ACCENT).then(|| hex(value))
}

fn luminance(c: Rgba) -> f32 {
    let lin = |v: f32| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast; a translucent `fg` is composited onto `bg` first.
fn contrast(fg: Rgba, bg: Rgba) -> f32 {
    let fg = mix(bg, Rgba { a: 1., ..fg }, fg.a);
    let (a, b) = (luminance(fg), luminance(bg));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Whether Mica is available (Windows 11 and not disabled by environment variable). Set once at startup.
static MICA_AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Records whether Mica is available (once, at startup); it is then on.
pub fn set_mica_available(on: bool) {
    MICA_AVAILABLE.store(on, Ordering::Relaxed);
    MICA.store(on, Ordering::Relaxed);
}

/// Whether Mica is available (Windows 11, not turned off by environment variable).
pub fn mica_available() -> bool {
    MICA_AVAILABLE.load(Ordering::Relaxed)
}

/// Mica window background (Windows 11): the frame becomes translucent and shows the material.
/// Off when the user picks Solid; cannot turn on where unavailable. Mica Alt and Acrylic count as
/// Mica here: the same surfaces show them.
pub fn set_mica(on: bool) {
    let on = on && mica_available();
    if MICA.swap(on, Ordering::Relaxed) != on {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether a translucent background (Mica, Mica Alt or Acrylic) is on. Pure black has none.
pub fn mica() -> bool {
    MICA.load(Ordering::Relaxed) && !pure_black()
}

/// The material behind the translucent surfaces is Acrylic, which shows the windows behind and
/// not only the wallpaper, so those surfaces get a heavier layer ([`ACRYLIC_COVER`]).
pub fn set_acrylic(on: bool) {
    if ACRYLIC.swap(on, Ordering::Relaxed) != on {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the translucent background is Acrylic.
pub fn acrylic() -> bool {
    mica() && ACRYLIC.load(Ordering::Relaxed)
}

/// How much of what Mica's layers leave showing Acrylic's layers cover too. Acrylic is lighter
/// and busier than Mica (other windows' text and edges show through, blurred), so the layers need
/// more of their own color for text to stay legible over it. The frame (sidebar and top bar) shows
/// more of what is behind; the paper under the list keeps more of its color, since most of the
/// text is there. Each is the lowest that keeps muted text at 4.5:1 over a mid-gray backdrop.
const ACRYLIC_FRAME_COVER: f32 = 0.2;
const ACRYLIC_PAPER_COVER: f32 = 0.42;

/// The opacity of a layer over Acrylic, for one whose opacity over Mica is `mica`, covering
/// `cover` of what Mica's layer leaves showing.
const fn acrylic_alpha(mica: f32, cover: f32) -> f32 {
    mica + (1. - mica) * cover
}

/// The opacity of a translucent layer over the current material, given its opacity over Mica.
fn over_material(mica: f32, cover: f32) -> f32 {
    if acrylic() {
        acrylic_alpha(mica, cover)
    } else {
        mica
    }
}

// --- Background tint ---

/// Frame (sidebar, top bar) tint: light theme ground, dark theme ground (0xRRGGBB).
static TINT: [AtomicU32; 2] = [AtomicU32::new(NO_ACCENT), AtomicU32::new(NO_ACCENT)];
/// Paper gets a lighter tint: light and dark surface, plus the translucent paper base under Mica (light, dark).
static PAPER_TINT: [AtomicU32; 4] = [
    AtomicU32::new(NO_ACCENT),
    AtomicU32::new(NO_ACCENT),
    AtomicU32::new(NO_ACCENT),
    AtomicU32::new(NO_ACCENT),
];
/// Floating layers (menus, dropdowns, tooltips, dialogs) in the dark theme get the frame's tint
/// at their own lightness, so they belong to the window they float over (#798). The light
/// theme's white overlays stay white.
static OVERLAY_TINT: AtomicU32 = AtomicU32::new(NO_ACCENT);

/// Max tint chroma (OKLCH): visible without competing with content.
const TINT_CHROMA: f32 = 0.035;
/// Paper gets half the tint: same hue as the frame, without skewing file icon and thumbnail colors.
const PAPER_TINT_CHROMA: f32 = 0.016;
/// Base color of the translucent paper under Mica in the light theme (dark: [`DarkShade`]).
const MICA_PAPER_LIGHT: u32 = 0x00ff_ffff;
/// The light theme's paper with "White files area" chosen: opaque, over any material.
const WHITE: u32 = 0x00ff_ffff;
/// Opacity of the paper over Mica: light, dark.
const PAPER_OVER_MICA: [f32; 2] = [0.7, 0.45];
/// Opacity of the frame over Mica in the light theme (dark: [`DarkShade`]).
const FRAME_OVER_MICA_LIGHT: f32 = 0.35;
/// Opacity of a tinted frame over Mica, in either theme: lighter, the material washes out the
/// color.
const TINTED_FRAME_OVER_MICA: f32 = 0.78;

/// Tints the frame with the hue of `color` (`None` is neutral gray). Pure black isn't tinted.
/// Returns whether it changed.
pub fn set_tint(color: Option<u32>) -> bool {
    let light = color.map(|rgb| hex(rgb & 0x00ff_ffff));
    let dark = light.filter(|_| dark_style() != DarkStyle::Pure);
    let stored = |tint: Option<Rgba>| tint.map_or(NO_ACCENT, pack);
    let values = [
        stored(light.map(|color| tint_for(color, &LIGHT))),
        stored(dark.map(|color| tint_for(color, dark_palette()))),
    ];
    let like = |color: Option<Rgba>, base: Rgba| {
        stored(color.map(|color| tint_like(color, base, PAPER_TINT_CHROMA)))
    };
    let paper = [
        like(light, LIGHT.surface),
        like(dark, dark_palette().surface),
        like(light, hex(MICA_PAPER_LIGHT)),
        like(dark, hex(dark_shade().mica_paper)),
    ];
    let overlay = stored(dark.map(|color| tinted_overlay(color, dark_palette())));
    let mut changed = OVERLAY_TINT.swap(overlay, Ordering::Relaxed) != overlay;
    for (slot, value) in TINT.iter().zip(values) {
        changed |= slot.swap(value, Ordering::Relaxed) != value;
    }
    for (slot, value) in PAPER_TINT.iter().zip(paper) {
        changed |= slot.swap(value, Ordering::Relaxed) != value;
    }
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Paper tinted with `color` in the current theme, for the settings preview.
pub fn paper_preview(color: Option<u32>) -> Rgba {
    let surface = p().surface;
    color.map_or(surface, |rgb| {
        tint_like(hex(rgb & 0x00ff_ffff), surface, PAPER_TINT_CHROMA)
    })
}

/// Frame tinted with `color` in the current theme, for the settings preview (`None` is neutral gray).
pub fn tint_preview(color: Option<u32>) -> Rgba {
    let palette = p();
    color.map_or(palette.ground, |rgb| {
        tint_for(hex(rgb & 0x00ff_ffff), palette)
    })
}

/// A mini window drawn in the light or dark theme whatever the current one is, for the Theme
/// preview tiles in Settings. Follows the chosen accent and background tint.
pub struct ModePreview {
    /// The window frame around the paper.
    pub frame: Rgba,
    /// The paper the list is on.
    pub paper: Rgba,
    /// Text lines and the selected row's label.
    pub ink: Rgba,
    /// Secondary lines and the sidebar.
    pub ink_faint: Rgba,
    /// The selected row and the accent marks.
    pub accent: Rgba,
}

/// Colors for a theme tile: light (`None`), or dark in that style. The stored tint and accent are
/// worked out for the style in use, so another dark tile shows its plain palette with the accent.
pub fn mode_preview(style: Option<DarkStyle>) -> ModePreview {
    let palette = style.map_or(&LIGHT, DarkStyle::palette);
    let dark = style.is_some();
    let slot = usize::from(dark);
    let in_use = style.is_none_or(|style| style == dark_style());
    let stored = |value: u32| (value != NO_ACCENT).then(|| hex(value));
    let tinted = |value: u32| stored(value).filter(|_| in_use);
    ModePreview {
        frame: if FRAME_PAPER.load(Ordering::Relaxed) {
            palette.surface
        } else {
            tinted(TINT[slot].load(Ordering::Relaxed)).unwrap_or(palette.ground)
        },
        paper: if !dark && WHITE_PAPER.load(Ordering::Relaxed) {
            hex(WHITE)
        } else {
            tinted(PAPER_TINT[slot].load(Ordering::Relaxed)).unwrap_or(palette.surface)
        },
        ink: alpha(palette.ink, palette.a_muted),
        ink_faint: alpha(palette.ink, palette.a_disabled),
        accent: stored(ACCENT[slot * 2].load(Ordering::Relaxed)).unwrap_or(palette.signal),
    }
}

/// Frame color: same lightness as the original ground (text contrast unchanged), with the hue and a little chroma of `color`.
fn tint_for(color: Rgba, palette: &Palette) -> Rgba {
    tint_like(color, palette.ground, TINT_CHROMA)
}

/// The dark theme's overlay tinted with `color` the way the frame is ([`tint_for`]): the
/// overlay's lightness, so text on menus keeps its contrast, with the tint's hue and chroma.
fn tinted_overlay(color: Rgba, palette: &Palette) -> Rgba {
    tint_like(color, palette.overlay, TINT_CHROMA)
}

/// Lightness of `base`, hue of `color`, chroma capped at `max_chroma`.
fn tint_like(color: Rgba, base: Rgba, max_chroma: f32) -> Rgba {
    let (_, chroma, hue) = to_oklch(color);
    let (lightness, _, _) = to_oklch(base);
    in_gamut(lightness, chroma.min(max_chroma), hue)
}

/// Tinted paper (`which`: 0 is surface, 2 the Mica paper base), or `None` if untinted.
fn paper_tint(which: usize) -> Option<Rgba> {
    let value = PAPER_TINT[which + usize::from(is_dark())].load(Ordering::Relaxed);
    (value != NO_ACCENT).then(|| hex(value))
}

/// Draws the frame (sidebar, top bar) in the paper's color, like the file list: its white in
/// the light theme, its dark in the dark one, instead of a frame of its own (#576). Under a
/// translucent material it is the paper's layer, so the material shows through as much as it
/// does under the list. Returns whether it changed.
pub fn set_frame_paper(on: bool) -> bool {
    let changed = FRAME_PAPER.swap(on, Ordering::Relaxed) != on;
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Whether the frame is drawn in the paper's color ([`set_frame_paper`]); in pure black it has no
/// other.
pub fn frame_is_paper() -> bool {
    FRAME_PAPER.load(Ordering::Relaxed) || pure_black()
}

/// Draws the light theme's paper in opaque white instead of its near-white over the material;
/// the dark theme is unchanged. Returns whether it changed.
pub fn set_white_paper(on: bool) -> bool {
    let changed = WHITE_PAPER.swap(on, Ordering::Relaxed) != on;
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// The paper is opaque white now: [`set_white_paper`] in the light theme.
fn white_paper() -> bool {
    !is_dark() && WHITE_PAPER.load(Ordering::Relaxed)
}

/// Window ground, tinted when a background tint is set.
fn ground() -> Rgba {
    let value = TINT[usize::from(is_dark())].load(Ordering::Relaxed);
    if value == NO_ACCENT {
        p().ground
    } else {
        hex(value)
    }
}

fn tinted() -> bool {
    TINT[usize::from(is_dark())].load(Ordering::Relaxed) != NO_ACCENT
}

/// Switches theme to follow the system light/dark mode. Windows must repaint afterwards.
pub fn set_dark(dark: bool) {
    if IS_DARK.swap(dark, Ordering::Relaxed) != dark {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the dark theme is showing.
pub fn is_dark() -> bool {
    IS_DARK.load(Ordering::Relaxed)
}

/// Picks the dark theme's style. Returns whether it changed; set it before the accent and tint,
/// which are worked out against the palette.
pub fn set_dark_style(style: DarkStyle) -> bool {
    let changed = DARK_STYLE.swap(style as u8, Ordering::Relaxed) != style as u8;
    if changed {
        LOOK.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

fn dark_style() -> DarkStyle {
    let stored = DARK_STYLE.load(Ordering::Relaxed);
    [DarkStyle::Gray, DarkStyle::Pure]
        .into_iter()
        .find(|style| *style as u8 == stored)
        .unwrap_or_default()
}

/// The window is showing in pure black.
pub fn pure_black() -> bool {
    is_dark() && dark_style() == DarkStyle::Pure
}

fn dark_palette() -> &'static Palette {
    dark_style().palette()
}

fn dark_shade() -> &'static DarkShade {
    match dark_style() {
        DarkStyle::Black => &BLACK_SHADE,
        DarkStyle::Gray => &GRAY_SHADE,
        DarkStyle::Pure => &PURE_SHADE,
    }
}

fn p() -> &'static Palette {
    if is_dark() { dark_palette() } else { &LIGHT }
}

const fn alpha(c: Rgba, a: f32) -> Rgba {
    Rgba { a, ..c }
}

/// Interpolates between two colors including alpha, for animation frames.
pub fn blend(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0., 1.);
    Rgba {
        r: from.r + (to.r - from.r) * t,
        g: from.g + (to.g - from.g) * t,
        b: from.b + (to.b - from.b) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

fn mix(base: Rgba, other: Rgba, t: f32) -> Rgba {
    Rgba {
        r: base.r + (other.r - base.r) * t,
        g: base.g + (other.g - base.g) * t,
        b: base.b + (other.b - base.b) * t,
        a: 1.,
    }
}

// --- Semantic: surfaces ---

/// Frame the sidebar and top bar are drawn on. Nearly transparent under Mica, with a slight scrim
/// so text stays readable on bright wallpapers.
pub fn frame() -> Rgba {
    if frame_is_paper() {
        return paper();
    }
    let base = mix(ground(), signal(), p().frame_tint);
    if !mica() {
        return base;
    }
    // Use a heavier layer when tinted, otherwise the material washes out the color.
    alpha(
        base,
        over_material(
            if tinted() {
                TINTED_FRAME_OVER_MICA
            } else if is_dark() {
                dark_shade().frame_over_mica
            } else {
                FRAME_OVER_MICA_LIGHT
            },
            ACRYLIC_FRAME_COVER,
        ),
    )
}

/// The frame's color without Mica's transparency, for what is drawn over the content (the
/// collapsed sidebar opened on hover), which must hide what is under it.
pub fn frame_solid() -> Rgba {
    if frame_is_paper() {
        return surface();
    }
    mix(ground(), signal(), p().frame_tint)
}

/// The highlight of the active tab in the sidebar: the paper, as if the list showed through, or
/// the neutral selection when the frame is the paper already and the paper wouldn't show on it. In the dark theme the paper is only a step above
/// the frame, so the active tab hardly stood out from the others (#1150): it is lifted a little
/// toward the ink ([`HERE_LIFT_DARK`]), about as far as the selection is from the paper.
pub fn here_fill() -> Rgba {
    if frame_is_paper() {
        return selection();
    }
    let paper = paper();
    if !is_dark() {
        return paper;
    }
    Rgba {
        a: paper.a,
        ..mix(paper, p().ink, HERE_LIFT_DARK)
    }
}

/// How far [`here_fill`] moves from the paper toward the ink in the dark theme: the near-black
/// paper #18191b becomes #252628, the gray one's #272727 #353535 (the overlay's gray).
const HERE_LIFT_DARK: f32 = 0.07;

/// The edge of [`here_fill`]: the hairline in the light theme; a little stronger in the dark one
/// (12% ink, the hairline's 8%), so the active tab's outline shows on the dark frame (#1150).
pub fn here_line() -> Rgba {
    if is_dark() {
        alpha(p().ink, 0.12)
    } else {
        line()
    }
}

/// Paper (list, preview): a translucent layer over the material under Mica (like WinUI's Layer), solid surface otherwise.
pub fn paper() -> Rgba {
    if white_paper() {
        return hex(WHITE);
    }
    if !mica() {
        return surface();
    }
    let base = paper_tint(2).unwrap_or_else(|| {
        hex(if is_dark() {
            dark_shade().mica_paper
        } else {
            MICA_PAPER_LIGHT
        })
    });
    alpha(
        base,
        over_material(PAPER_OVER_MICA[usize::from(is_dark())], ACRYLIC_PAPER_COVER),
    )
}

/// Selected items in navigation-style lists (sidebar, recycle bin rows, settings pages): a
/// neutral wash strong enough to read at a glance on its own.
pub fn selection() -> Rgba {
    alpha(
        p().ink,
        if is_dark() {
            dark_shade().selection
        } else {
            0.10
        },
    )
}

/// Selected rows in the file list and keyboard-driven pickers: the accent wash while the list
/// has keyboard focus (like Files and File Explorer), a neutral one once focus moves elsewhere,
/// so the active pane stands out in split view. Stronger than [`signal_wash`] in the dark theme
/// (#1308).
pub fn list_selection(focused: bool) -> Rgba {
    if focused {
        accent_over(&ACCENT_SELECTED, p().a_selected)
    } else {
        wash_strong()
    }
}

/// What follows the pointer while something is dragged: the overlay, lifted off the page, in the
/// interface's font.
pub fn lifted<E: UiFont>(element: E) -> E {
    element.bg(overlay()).shadow(elev_float()).ui_font()
}

/// Settings cards: on the paper, slightly lighter (like Windows 11 Settings cards). Border uses `line()`.
/// The page a text, Markdown or document preview sits on in the preview pane: a card with a hairline
/// edge, so it reads as a sheet rather than a hole in the pane.
pub fn preview_sheet<E: gpui::Styled>(element: E) -> E {
    element
        .rounded(r_8())
        .border_1()
        .border_color(line())
        .bg(card())
}

/// A part of a rounded frame that is drawn in several, one below the other: the sides, and the
/// top and the bottom with their corners in its `first` and `last` part.
pub fn framed_part<E: gpui::Styled>(element: E, first: bool, last: bool) -> E {
    let mut part = element.border_x_1().border_color(line());
    if first {
        part = part.border_t_1().rounded_t(r_8());
    }
    if last {
        part = part.border_b_1().rounded_b(r_8());
    }
    part
}

/// The fill of a card (a group of settings, a panel) on the paper.
pub fn card() -> Rgba {
    if is_dark() {
        alpha(hex(0xffffff), 0.045)
    } else {
        alpha(hex(0xffffff), 0.8)
    }
}
/// The fill of what rests in the sidebar in a frame of its own (a group of favorites), its edge
/// [`line`]: about halfway from the frame to [`here_fill`].
pub fn tray() -> Rgba {
    alpha(hex(0xffffff), if is_dark() { 0.025 } else { 0.4 })
}
/// Paper: file list, preview.
pub fn surface() -> Rgba {
    paper_tint(0).unwrap_or_else(|| p().surface)
}
/// Overlays: menus, tooltips, dialogs. In the dark theme they take the background tint, when one
/// is set, like the sidebar (#798); the light theme's stay white.
pub fn overlay() -> Rgba {
    if is_dark() {
        let value = OVERLAY_TINT.load(Ordering::Relaxed);
        if value != NO_ACCENT {
            return hex(value);
        }
    }
    p().overlay
}
/// Content set aside while something else is edited over it (the layout editor's file list):
/// faded toward the paper, so it recedes the same in both themes (a dark veil barely shows
/// on dark paper, and greys light paper as if disabled).
pub fn fade() -> Rgba {
    alpha(surface(), 0.62)
}
/// Dialog backdrop.
pub fn veil() -> Rgba {
    alpha(p().veil, 0.32)
}
/// Lighter backdrop for transient overlays (Ctrl+T): dims the window enough to focus the panel
/// without hiding where you are.
pub fn scrim() -> Rgba {
    alpha(p().veil, 0.20)
}
/// Quick Look backdrop: darker than the dialog veil, so the window recedes and the media in front
/// reads like a photo viewer.
pub fn scrim_strong() -> Rgba {
    alpha(p().veil, if is_dark() { 0.55 } else { 0.40 })
}
/// Quick Look's stage behind images and PDF pages: the frame color, a step below the card, so
/// media edges stay visible without a border.
pub fn stage() -> Rgba {
    p().ground
}
/// Quick Look's video player (#37) sits on the picture in either theme, like a native player:
/// black around the picture, and light controls over a dark scrim.
const VIDEO_BLACK: Rgba = Rgba {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const VIDEO_WHITE: Rgba = Rgba {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
/// The video stage: black, as players letterbox.
pub fn video_stage() -> Rgba {
    VIDEO_BLACK
}
/// The bottom of the scrim behind the video's controls (it fades up to [`video_scrim_clear`]).
pub fn video_scrim() -> Rgba {
    alpha(VIDEO_BLACK, 0.6)
}
/// The top of the scrim: clear, in the scrim's color.
pub fn video_scrim_clear() -> Rgba {
    alpha(VIDEO_BLACK, 0.)
}
/// The video controls' icons and text.
pub fn video_ink() -> Rgba {
    alpha(VIDEO_WHITE, 0.95)
}
/// The video controls' quieter text (the length).
pub fn video_ink_muted() -> Rgba {
    alpha(VIDEO_WHITE, 0.7)
}
/// The seek and volume tracks.
pub fn video_track() -> Rgba {
    alpha(VIDEO_WHITE, 0.3)
}
/// A video control under the pointer.
pub fn video_wash() -> Rgba {
    alpha(VIDEO_WHITE, 0.16)
}
/// The time label over the seek bar.
pub fn video_tip() -> Rgba {
    alpha(VIDEO_BLACK, 0.8)
}

/// Transparent, in the ink's color (so fades between it and the ink stay that color).
pub fn clear() -> Rgba {
    alpha(p().ink, 0.)
}

// --- Semantic: text ---

/// Body text.
pub fn text() -> Rgba {
    p().ink
}
/// The dark theme's text color, whatever theme is showing (for icons made once, drawn only on dark).
pub fn dark_text() -> Rgba {
    dark_palette().ink
}
/// Secondary (>= 7:1): dates, types, sizes.
pub fn text_muted() -> Rgba {
    alpha(p().ink, p().a_muted)
}
/// Tertiary (>= 4.5:1): column headers, captions and hints, shortcut hints, empty states' icons.
pub fn text_subtle() -> Rgba {
    alpha(p().ink, p().a_subtle)
}
/// Tertiary text on floating surfaces (Quick Look's details line and key hints): the dark
/// overlay is lighter than the paper, so the subtle ink is lifted a little to keep 4.5:1.
pub fn text_subtle_raised() -> Rgba {
    alpha(p().ink, subtle_raised(p()))
}
const fn subtle_raised(p: &Palette) -> f32 {
    p.a_subtle + RAISED_LIFT
}
/// Extra ink for subtle text on overlays.
const RAISED_LIFT: f32 = 0.05;
/// Text and icons of a control that can't be used now and has no fill of its own (outlined,
/// subtle and quiet buttons, icon buttons, menu rows). On a filled control it is
/// [`text_on_disabled`].
pub fn text_disabled() -> Rgba {
    alpha(p().ink, p().a_disabled)
}
pub(crate) fn placeholder() -> Hsla {
    Hsla::from(text_subtle())
}

// --- Semantic: lines and fills ---

/// Hairlines: dividers and borders.
pub fn line() -> Rgba {
    alpha(p().ink, p().a_line)
}
/// Lines that must be seen: an outlined button's edge, an unchecked check box. A text box's edge
/// is the hairline [`line`] at rest and [`signal_line`] while it has the focus.
pub fn line_strong() -> Rgba {
    alpha(p().ink, p().a_line_strong)
}
/// Under the pointer: outlined and quiet buttons, quiet icon buttons, menu and list rows, a toggle
/// that is off. Also a text box's fill at rest.
pub fn wash() -> Rgba {
    alpha(p().ink, p().a_wash)
}
/// Pressed: outlined, subtle and quiet buttons, icon buttons, menu rows, a toggle that is off.
/// Also under the pointer where the light [`wash`] would vanish (icon buttons in a bar, subtle
/// buttons), a toggle that is on, the row the arrow keys are on and an unfocused selection.
pub fn wash_strong() -> Rgba {
    alpha(p().ink, p().a_wash_strong)
}

// --- Semantic: signal ---

/// Accent (Arke orange by default): selection, focus, primary buttons, progress.
pub fn signal() -> Rgba {
    accent(0).unwrap_or_else(|| p().signal)
}
/// What is chosen or marked outside lists: a place a drag is over, a filter that is set, the
/// active pane's tab.
pub fn signal_wash() -> Rgba {
    accent_over(&ACCENT_WASH, p().a_signal_wash)
}

/// The accent as a wash: as strong as `slots` has it for the custom accent, else `arke`.
fn accent_over(slots: &[AtomicU32; 2], arke: f32) -> Rgba {
    let value = slots[usize::from(is_dark())].load(Ordering::Relaxed);
    let strength = if value == NO_ACCENT {
        arke
    } else {
        f32::from_bits(value)
    };
    alpha(signal(), strength)
}
/// The keyboard cursor of the list and the tree, and a focused text box's edge. A control with
/// the keyboard focus shows [`focus_ring`] instead.
pub fn signal_line() -> Rgba {
    alpha(signal(), 0.55)
}
/// A faint wash of the accent over controls that stay readable through it (the layout
/// editor's regions): fainter than a selection, so it doesn't read as one.
pub fn signal_tint() -> Rgba {
    alpha(signal(), if is_dark() { 0.10 } else { 0.07 })
}
/// The paper of a split tab's active pane, under its accent edge: the faintest wash of the
/// accent, behind the rows, so which side the keys go to shows at a glance without reading as a
/// selection (half of [`signal_tint`]).
pub fn active_paper_tint() -> Rgba {
    alpha(signal(), if is_dark() { 0.05 } else { 0.035 })
}
/// A wash of the danger color for a place that takes things away (the layout editor's bin);
/// `strong` while something it takes is over it.
pub fn danger_wash(strong: bool) -> Rgba {
    let a = match (strong, is_dark()) {
        (false, true) => 0.12,
        (false, false) => 0.07,
        (true, true) => 0.30,
        (true, false) => 0.18,
    };
    alpha(danger(), a)
}
/// The danger color, faded: the dashed edge of a place that takes things away.
pub fn danger_line() -> Rgba {
    alpha(danger(), 0.6)
}
/// Text selection: behind selected text in a text box and in the app's previews.
pub fn text_selection() -> Rgba {
    alpha(signal(), 0.28)
}
/// Behind the words a search found, in the names it lists: well above a selected row's wash, so
/// they show on one too, and below [`text_selection`], which they aren't.
pub fn found_wash() -> Rgba {
    alpha(signal(), FOUND_WASH)
}
const FOUND_WASH: f32 = 0.24;
/// What is drawn over the lights of the highlights after an update, which are the same whatever
/// the theme's tint.
pub struct OverLights {
    /// Titles.
    pub text: Rgba,
    /// The sentences under them.
    pub soft: Rgba,
    /// Borders.
    pub line: Rgba,
    /// Behind what is chosen.
    pub on: Rgba,
}
/// The colors over the lights, for the theme's light or dark.
pub fn over_lights() -> OverLights {
    if is_dark() {
        OverLights {
            text: gpui::rgb(0xf4eff0),
            soft: gpui::rgb(0xc4b8bb),
            line: gpui::rgba(0xffffff1f),
            on: gpui::rgba(0xffffff14),
        }
    } else {
        OverLights {
            text: gpui::rgb(0x201b1c),
            soft: gpui::rgb(0x544b4d),
            line: gpui::rgba(0x3a2a3a22),
            on: gpui::rgba(0xffffff99),
        }
    }
}
/// Text on the signal color.
pub fn on_signal() -> Rgba {
    accent(1).unwrap_or_else(|| p().on_signal)
}
/// Only for destructive actions and errors, always paired with an icon.
pub fn danger() -> Rgba {
    p().danger
}
/// Above this fraction used, a drive's usage bar turns to the danger color.
pub const USAGE_DANGER: f32 = 0.9;
/// The fill of a drive's usage bar (the sidebar's and Home's): the accent, like other progress,
/// red when nearly full. A gray bar left the accent nowhere on Home, so a new accent looked like it
/// did nothing (#716).
pub fn usage_fill(used: f32) -> Rgba {
    if used > USAGE_DANGER {
        danger()
    } else {
        signal()
    }
}
/// Error InfoBar fill; text on it stays `text()` (>= 10:1), only the icon uses `danger()`.
pub fn danger_surface() -> Rgba {
    p().danger_surface
}
/// The UAC shield's colors (`components::uac_shield`): Windows' own, the same in every theme
/// and accent, so the shield reads as the system's mark. Its light edge keeps it apart from an
/// accent fill.
pub fn uac_edge() -> Rgba {
    hex(0xffffff)
}
/// The UAC shield's blue quarters.
pub fn uac_blue() -> Rgba {
    hex(0x2b6fd6)
}
/// The UAC shield's gold quarters.
pub fn uac_gold() -> Rgba {
    hex(0xf9c21b)
}
/// The shortcut arrow's plate. Its three colors are those of the shell's own overlay, the same in
/// every theme and accent: it is drawn beside shortcuts whose icons have that overlay in them.
pub fn link_plate() -> Rgba {
    hex(0xffffff)
}
/// The shortcut arrow's edge.
pub fn link_edge() -> Rgba {
    hex(0xd6dce6)
}
/// The shortcut arrow itself.
pub fn link_arrow() -> Rgba {
    hex(0x0f8bdb)
}
/// Cloud file available on this device (status icon, always paired with an icon).
pub fn synced() -> Rgba {
    p().synced
}
/// A tag's color (#312): the set has a shade for each theme, one the user mixed is moved toward
/// what can be told from the paper, as the accent is.
pub fn tag(color: TagColor) -> Rgba {
    use TagColor as T;
    let (light, dark) = match color {
        T::Red => (0xd13438, 0xf1707b),
        T::Orange => (0xd0630a, 0xf09a4c),
        T::Yellow => (0xb8860b, 0xe5bd3f),
        T::Green => (0x2e8b3a, 0x6cc073),
        T::Teal => (0x0e8a8a, 0x45c3c0),
        T::Blue => (0x0078d4, 0x5fb2f5),
        T::Purple => (0x8e4ec6, 0xbf94ec),
        T::Gray => (0x69797e, 0xa3afb4),
        T::Custom(rgb) => return mixed_tag(rgb),
    };
    hex(if is_dark() { dark } else { light })
}

/// [`tag`] for a color the user mixed, worked out once for each look.
fn mixed_tag(rgb: u32) -> Rgba {
    thread_local! {
        static MIXED: RefCell<HashMap<(u32, bool, DarkStyle), Rgba>> = RefCell::default();
    }
    let look = (rgb, is_dark(), dark_style());
    MIXED.with_borrow_mut(|mixed| {
        *mixed
            .entry(look)
            .or_insert_with(|| accent_for(hex(rgb), p()).0)
    })
}

/// Behind a tag's name written out, in the tag's color.
pub fn tag_wash(color: TagColor) -> Rgba {
    alpha(tag(color), 0.24)
}

/// Folder compare badge for an item only one side has; always a text label, never color alone.
pub fn diff_unique() -> Rgba {
    p().diff_unique
}
/// Folder compare badge for an item that differs between the sides (newer, older, different).
pub fn diff_changed() -> Rgba {
    p().diff_changed
}
/// Fill behind a folder compare badge, from its text color.
pub const fn diff_wash(color: Rgba) -> Rgba {
    alpha(color, 0.12)
}
/// Cloud file waiting for or in the middle of a transfer (status icon, paired with its tooltip).
pub fn syncing() -> Rgba {
    text_muted()
}

// --- Semantic: control states ---
//
// A filled control (an accent or danger button, a switch or check box that is on) never changes
// its opacity to show a state: under Mica and Acrylic the paper is translucent, and a faded fill
// lets the desktop show through the control. Its states are colors of their own, derived from the
// fill as the accent is from the user's color ([`accent_for`]): same hue and chroma, another
// lightness. Text on them stays [`on_signal`].
//
// Controls without a fill (outlined, subtle and quiet buttons, icon buttons, menu rows) lay
// [`wash`] under the pointer and [`wash_strong`] while pressed, and draw their text and icons in
// [`text_disabled`] when they can't be used.

/// How far a filled control's fill moves in OKLCH lightness under the pointer, toward the paper:
/// about as far as Fluent's secondary accent fill (the accent at 90% over the paper) looks, but
/// opaque.
const HOVER_SHIFT: f32 = 0.04;
/// How far it moves while pressed: about Fluent's tertiary accent fill (80%).
const PRESSED_SHIFT: f32 = 0.08;

/// `fill` moved `shift` in OKLCH lightness toward the paper of the light or `dark` theme (lighter
/// in the light theme, darker in the dark one), keeping its hue; its chroma is lowered only where
/// the new lightness can't show it.
fn toward_paper(fill: Rgba, dark: bool, shift: f32) -> Rgba {
    let (l, c, h) = to_oklch(fill);
    let l = if dark { l - shift } else { l + shift };
    in_gamut(l.clamp(0., 1.), c, h)
}

/// The fill of an accent-filled control under the pointer: a primary button, a switch or check
/// box that is on.
pub fn accent_hover() -> Rgba {
    toward_paper(signal(), is_dark(), HOVER_SHIFT)
}
/// The fill of an accent-filled control while pressed.
pub fn accent_pressed() -> Rgba {
    toward_paper(signal(), is_dark(), PRESSED_SHIFT)
}
/// The fill of a danger-filled control (the OK of a dialog that deletes) under the pointer.
pub fn danger_hover() -> Rgba {
    toward_paper(danger(), is_dark(), HOVER_SHIFT)
}
/// The fill of a danger-filled control while pressed.
pub fn danger_pressed() -> Rgba {
    toward_paper(danger(), is_dark(), PRESSED_SHIFT)
}
/// The fill of a filled control that can't be used now (a primary or danger button, a switch or
/// check box that is on): a neutral gray, not a faded accent, as Fluent draws a disabled accent
/// button. A faded accent would still read as the one to press.
pub fn fill_disabled() -> Rgba {
    alpha(p().ink, p().a_fill_disabled)
}
/// Text and icons on [`fill_disabled`] (a disabled primary button's label, the check of a
/// disabled check box). The fill is light enough that the disabled ink keeps about the contrast
/// it has on the paper (`tests::disabled_fills_read_as_disabled`), so it is that ink: a disabled
/// filled button reads as dimmed as a disabled outlined one beside it.
pub fn text_on_disabled() -> Rgba {
    text_disabled()
}

/// The keyboard focus ring: a line in the text color just inside the control's edge, as Windows
/// draws it. The text color, not the accent, so it shows on what the accent fills (a switch that
/// is on, the picked tile). Inside, drawn over the control, so it moves nothing; a shadow outside
/// would show through the translucent fill of dropdowns and selected rows and tint them whole.
/// For controls only: the list's and tree's cursor and a focused text box use [`signal_line`].
pub fn focus_ring() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: text().into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: true,
    }]
}

// --- Shadows ---

fn hairline(color: Rgba) -> BoxShadow {
    BoxShadow {
        color: color.into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(1.),
        inset: false,
    }
}

/// A 1 px ring just inside the element, over its background (but under its children).
fn inner_hairline(color: Rgba) -> BoxShadow {
    BoxShadow {
        inset: true,
        ..hairline(color)
    }
}

/// Dark theme: the 1 px near-black outline around raised surfaces. Gray-on-gray layers need a
/// crisp dark edge to separate (WinUI does the same); the light theme doesn't. 45%, not 60%: the
/// darker line read as a pen stroke along the sidebar (#1147).
fn dark_outline() -> BoxShadow {
    hairline(alpha(hex(0x000000), 0.45))
}

/// Dark theme: the light inner edge of floating surfaces (ink at this opacity), so menus and
/// popovers read as lit from above instead of blending into the paper.
const FLOAT_EDGE: f32 = 0.14;

fn drop_shadow(color: Rgba, y: f32, blur: f32) -> BoxShadow {
    BoxShadow {
        color: color.into(),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// Light theme: the edge of a floating surface, a contact shadow all round (no offset, a small
/// sigma) in place of a drawn hairline (#403). The hairline was darker than the shadow right
/// beside it, so the edge read as a pen stroke; the contact shadow is darkest at the edge and
/// fades into the ambient shadow over two or three pixels, which still separates white from
/// white paper (Fluent's light shadows work the same way). Like every drop shadow it also fills
/// the area under the element, which only shows through translucent surfaces.
fn light_edge(opacity: f32, sigma: f32) -> BoxShadow {
    drop_shadow(alpha(p().veil, opacity), 0., sigma)
}

/// Cards: a single hairline border.
pub fn elev_1() -> Vec<BoxShadow> {
    vec![hairline(line())]
}
/// Raised paper (the list sheet, Home, Settings).
///
/// The first shadow is always the outer edge. In the
/// dark theme the paper gets a near-black outline plus a faint inner line, except under Mica:
/// drop shadows are painted as full rectangles under the element, and Mica paper is
/// translucent, so a dark outline there would darken the whole sheet.
///
/// The drop is faint and wide (dark 18%, light 6%, 4 px down, sigma 32): the sheet lies on the
/// frame rather than floating over it, as File Explorer's navigation pane meets its content.
/// The old one (35% and 10%, 8 px down, sigma 24) laid a dark strip along the sidebar's side
/// of the sheet (#1147): under the translucent paper only part of the shadow shows, so it
/// was darker just outside the sheet's edge than under it.
pub fn elev_2() -> Vec<BoxShadow> {
    let drop = drop_shadow(
        alpha(p().veil, if is_dark() { 0.18 } else { 0.06 }),
        4.,
        32.,
    );
    if is_dark() && !mica() {
        vec![dark_outline(), drop, inner_hairline(line())]
    } else {
        vec![hairline(line()), drop]
    }
}
/// Tooltips: lighter than menus. No dark outline (on a small label it reads as a black ring), a
/// faint edge and a short, soft shadow, so the tip floats without weighing on what it explains.
/// The light theme's edge is the lightest of the floating ones (12%, sigma 1.5).
pub fn elev_tooltip() -> Vec<BoxShadow> {
    let drop = drop_shadow(alpha(p().veil, if is_dark() { 0.22 } else { 0.08 }), 2., 8.);
    if is_dark() {
        vec![inner_hairline(alpha(p().ink, 0.08)), drop]
    } else {
        vec![light_edge(0.12, 1.5), drop]
    }
}

/// Floating surfaces: toasts, popovers, drag previews, the tab ghost.
///
/// The same natural shape as [`elev_3`], one step lower: darkest at the edge and fading out
/// smoothly all round, a little heavier below, with no dark outline (#403). `blur_radius` is the
/// Gaussian's sigma. The dark theme has a contact shadow (1 px down, sigma 2) under an ambient one
/// (3 px down, sigma 6: half of `elev_3`'s, and lighter); the lit inner edge separates gray from
/// gray. The light theme has a [`light_edge`] (14%, sigma 1.5) under one close drop (8%, 2 px
/// down, sigma 5). The old drop (8 px down, sigma 24) left a long tail below the outline. Drop
/// shadows also fill the area under the element, which shows through the translucent slide card,
/// so the layers there add up to about the old drop's darkness in the dark theme (36%); the light
/// drop is a little lighter than before (was 10%) so the card darkens by only about 2% more.
pub fn elev_float() -> Vec<BoxShadow> {
    if is_dark() {
        vec![
            drop_shadow(alpha(p().veil, 0.22), 1., 2.),
            drop_shadow(alpha(p().veil, 0.18), 3., 6.),
            inner_hairline(alpha(p().ink, FLOAT_EDGE)),
        ]
    } else {
        vec![
            light_edge(0.14, 1.5),
            drop_shadow(alpha(p().veil, 0.08), 2., 5.),
        ]
    }
}
/// Dark theme: the light inner edge of menus, softer than other floating surfaces' (a menu is
/// full of rows, and a brighter edge read as a frame around them).
const MENU_EDGE: f32 = 0.10;

/// Menus (context menus, path bar menus, dropdowns): close to the system's own menus (#275).
///
/// The dark theme has the shape of [`elev_3`] and [`elev_float`] (#798): a contact shadow (1 px
/// down, sigma 2, 22%) under an ambient one (6 px down, sigma 12, 24%), and no dark outline: the
/// old 60% black ring under a 35% drop read as a black edge with a hard shadow, as on dialogs
/// before #403. The lit inner edge ([`MENU_EDGE`]) is the 1 px translucent edge that separates
/// gray from gray. The popup window leaves room for all of it (`popup::SHADOW_*`). The light
/// theme's edge is a [`light_edge`] (16%, sigma 1.5), between a tooltip's and a dialog's, under one
/// drop (12%, 3 px down, sigma 10).
pub fn elev_menu() -> Vec<BoxShadow> {
    if is_dark() {
        vec![
            drop_shadow(alpha(p().veil, 0.22), 1., 2.),
            drop_shadow(alpha(p().veil, 0.24), 6., 12.),
            inner_hairline(alpha(p().ink, MENU_EDGE)),
        ]
    } else {
        vec![
            light_edge(0.16, 1.5),
            drop_shadow(alpha(p().veil, 0.12), 3., 10.),
        ]
    }
}
/// Dialogs, Ctrl+T, Quick Look and the flyouts (view, sort and search options, the operation
/// center).
///
/// Shaped like a real shadow: darkest right at the edge, fading out smoothly all round and only a
/// little heavier below (#403). GPUI's `blur_radius` is the Gaussian's sigma (a CSS blur of
/// twice that). The dark theme has a short contact shadow (1 px down, sigma 3) under an ambient
/// one (6 px down, sigma 12), and no dark outline: a black line darker than the shadow beside it
/// read as a pen stroke, and the old drop (24 px down, sigma 56) hung a gray smudge far below the
/// surface. The lit inner edge still separates gray from gray. The light theme has no hairline
/// either: a [`light_edge`] (16%, sigma 2, the widest of the floating ones) under one close drop
/// (16%, 3 px down, sigma 8), so it stays at two layers. Its edge pixel is now about 13% darker
/// than the paper at the sides and 11% at the top, fading by 3 to 4% a pixel, where the hairline
/// was 17% next to a 7% shadow.
pub fn elev_3() -> Vec<BoxShadow> {
    if is_dark() {
        vec![
            drop_shadow(alpha(p().veil, 0.35), 1., 3.),
            drop_shadow(alpha(p().veil, 0.40), 6., 12.),
            inner_hairline(alpha(p().ink, FLOAT_EDGE)),
        ]
    } else {
        vec![
            light_edge(0.16, 2.),
            drop_shadow(alpha(p().veil, 0.16), 3., 8.),
        ]
    }
}

/// A window drawn on a page's lights (the welcome page's pictures): over a colored ground, so
/// deeper than what floats over the app's own surfaces, with a near drop and a far one.
pub fn elev_window() -> Vec<BoxShadow> {
    let (near, far) = if is_dark() {
        (0.22, 0.42)
    } else {
        (0.10, 0.20)
    };
    vec![
        hairline(line()),
        drop_shadow(alpha(p().veil, near), 2., 4.),
        drop_shadow(alpha(p().veil, far), 14., 20.),
    ]
}

// --- Segmented controls (view switcher, search scope) ---

/// The groove the segments sit in. It is recessed (darker than its background) so the selected
/// segment reads as a raised pill; the dark theme darkens instead of lightening, because the
/// thumb there is the overlay gray.
pub fn segment_track() -> Rgba {
    if is_dark() {
        alpha(hex(0x000000), 0.22)
    } else {
        alpha(p().ink, 0.06)
    }
}
/// The selected segment: white in the light theme, the overlay gray in the dark one.
pub fn segment_thumb() -> Rgba {
    p().overlay
}
/// The selected segment in a panel: in the dark theme [`segment_thumb`] is the panel's own color
/// and looks like a gap in the track, so this is a step lighter.
pub fn segment_thumb_on_overlay() -> Rgba {
    if is_dark() {
        blend(overlay(), text(), 0.08)
    } else {
        segment_thumb()
    }
}
/// The selected segment's lift: a hairline and a 1 px soft shadow.
pub fn elev_thumb() -> Vec<BoxShadow> {
    vec![
        hairline(line()),
        drop_shadow(alpha(p().veil, if is_dark() { 0.3 } else { 0.08 }), 1., 2.),
    ]
}

// --- File icons ---

/// Two-tone folder colors (same in both themes).
pub fn folder_colors() -> (Rgba, Rgba) {
    static C: OnceLock<(Rgba, Rgba)> = OnceLock::new();
    *C.get_or_init(|| (oklch(0.74, 0.14, 75.), oklch(0.85, 0.14, 87.)))
}

/// Large folder art (grid, preview), same in both themes: the back panel a little deeper than the
/// small icon's so the front flap stands off it, the paper peeking out between them, and the lit
/// top edge of the front flap.
pub fn folder_depth_colors() -> (Rgba, Rgba, Rgba) {
    static C: OnceLock<(Rgba, Rgba, Rgba)> = OnceLock::new();
    *C.get_or_init(|| {
        (
            oklch(0.72, 0.14, 72.),
            page_colors().0,
            oklch(0.92, 0.09, 92.),
        )
    })
}

/// The colors of a place's picture ([`crate::place_art`]): two flat pieces of one hue, and the
/// badge some have.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaceColors {
    /// The piece behind.
    pub light: Rgba,
    /// The piece in front, which carries the shape.
    pub deep: Rgba,
    /// The disc at the bottom right that tells one kind from another.
    pub badge: Rgba,
}

/// Lightness of the front and the back piece of a place's picture in the light and the dark theme:
/// the front reads as a graphic (3:1) on the theme's surfaces, the back stands off it.
const PLACE_L: [(f32, f32); 2] = [(0.53, 0.76), (0.64, 0.84)];

/// Colors of a place's picture (known folders, OneDrive, drives, servers) in the sidebar and on
/// Home, or `None` for icons drawn in the text color. Same rule as the file types: this theme's
/// fixed lightness with one hue per place, so no place shouts; devices are a muted steel.
pub fn place_colors(icon: Icon) -> Option<PlaceColors> {
    place_colors_in(icon, is_dark())
}

fn place_colors_in(icon: Icon, dark: bool) -> Option<PlaceColors> {
    let hue = place_hue(icon)?;
    let (deep, light) = PLACE_L[usize::from(dark)];
    Some(PlaceColors {
        light: in_gamut(light, hue.light, hue.hue),
        deep: in_gamut(deep, hue.deep, hue.hue),
        badge: in_gamut(deep, hue.badge.1, hue.badge.0),
    })
}

/// Lightness of a known folder's glyph on the folder's front ([`folder_glyph_color`]): darker
/// than the file types' so it reads as a graphic (3:1) on the light amber.
const FOLDER_GLYPH_L: f32 = 0.5;

/// Color of the glyph a known folder (Desktop, Downloads...) wears on the folder's front in the
/// file list (#915), by its place icon ([`Icon::KfDesktop`]...): the place's hue from
/// [`place_colors`], so the list and the sidebar agree. The folder is the same amber in both themes
/// ([`folder_colors`]), so the glyph is too. `None` for an icon with no glyph.
pub fn folder_glyph_color(icon: Icon) -> Option<Rgba> {
    icon.folder_glyph()?;
    let hue = place_hue(icon)?;
    Some(in_gamut(FOLDER_GLYPH_L, hue.deep, hue.hue))
}

/// A place's hue in degrees, how strong its front and back pieces are (OKLCH chroma), and its
/// badge's hue and chroma.
struct PlaceHue {
    hue: f32,
    deep: f32,
    light: f32,
    badge: (f32, f32),
}

const fn place_hue(icon: Icon) -> Option<PlaceHue> {
    /// A place with a color of its own.
    const fn own(hue: f32, deep: f32, light: f32) -> PlaceHue {
        PlaceHue {
            hue,
            deep,
            light,
            badge: (hue, deep),
        }
    }
    /// A server, by what it speaks: the badge a little stronger than the picture.
    const fn server(hue: f32) -> PlaceHue {
        PlaceHue {
            badge: (hue, 0.13),
            ..own(hue, 0.10, 0.09)
        }
    }
    /// The machine's own devices.
    const DEVICE: PlaceHue = own(250., 0.055, 0.045);
    Some(match icon {
        Icon::KfHome => own(50., 0.14, 0.11),
        Icon::KfUser => own(295., 0.14, 0.11),
        Icon::KfDesktop => own(225., 0.14, 0.11),
        Icon::KfDownload => own(148., 0.14, 0.11),
        Icon::KfDocuments => own(260., 0.14, 0.11),
        Icon::KfPictures => own(322., 0.14, 0.11),
        Icon::KfMusic => own(185., 0.10, 0.10),
        Icon::KfVideos => own(15., 0.14, 0.11),
        Icon::Cloud => own(240., 0.14, 0.11),
        Icon::Drive | Icon::DriveStick | Icon::Phone | Icon::Terminal => DEVICE,
        Icon::DriveUsb => PlaceHue {
            badge: (50., 0.15),
            ..DEVICE
        },
        Icon::Disc => own(300., 0.12, 0.09),
        // No disc in it: only the outline of one, nearly gray.
        Icon::DiscEmpty => own(300., 0.05, 0.05),
        Icon::NetDrive => server(195.),
        Icon::NetSftp => server(300.),
        Icon::NetWebdav => server(255.),
        Icon::NetFtp => server(45.),
        _ => return None,
    })
}

/// Page fill and outline (same in both themes: white paper).
pub const fn page_colors() -> (Rgba, Rgba) {
    (hex(0xfdfdfd), hex(0xa3a8b0))
}

/// The color of a file kind where it is told by color alone (the space bar in Properties). Evenly
/// spaced hues of this theme's lightness and chroma; kinds without one are neutral. The icons
/// have colors of their own ([`crate::file_art`]).
pub fn kind_color(kind: FileKind) -> Rgba {
    let hue = |h: f32| oklch(LIGHT.kind_l, LIGHT.kind_c, h);
    match kind {
        FileKind::Pdf => hue(25.),
        FileKind::Presentation => hue(60.),
        FileKind::Archive => hue(90.),
        FileKind::Spreadsheet => hue(145.),
        FileKind::Audio => hue(190.),
        FileKind::Document => hue(250.),
        FileKind::Code => hue(280.),
        FileKind::Image => hue(315.),
        FileKind::Video => hue(355.),
        FileKind::Folder
        | FileKind::Text
        | FileKind::Executable
        | FileKind::Shortcut
        | FileKind::Font
        | FileKind::DiskImage
        | FileKind::Other => text_subtle(),
    }
}

/// Code colors in the preview: same lightness and chroma as file types, different hues; comments use subtle text.
pub fn code_color(token: arke_core::highlight::Token) -> Rgba {
    use arke_core::highlight::Token;
    let hue = |h: f32| oklch(p().kind_l, p().kind_c, h);
    match token {
        Token::Keyword => hue(300.),
        Token::String => hue(145.),
        Token::Number => hue(60.),
        Token::Comment => text_subtle(),
    }
}

/// OKLCH to sRGB (`h` in degrees).
pub(crate) fn oklch(l: f32, c: f32, h: f32) -> Rgba {
    let lin = oklch_linear(l, c, h);
    let gamma = |x: f32| {
        let x = x.clamp(0., 1.);
        if x <= 0.003_130_8 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        }
    };
    Rgba {
        r: gamma(lin[0]),
        g: gamma(lin[1]),
        b: gamma(lin[2]),
        a: 1.,
    }
}

/// OKLCH to linear sRGB, unclamped; values outside 0-1 are out of the display gamut.
fn oklch_linear(l: f32, c: f32, h: f32) -> [f32; 3] {
    let (sin, cos) = h.to_radians().sin_cos();
    let (a, b) = (c * cos, c * sin);
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l3, m3, s3) = (l_.powi(3), m_.powi(3), s_.powi(3));
    [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ]
}

/// Displayable color at this lightness and hue with chroma at most `c`. Reduces chroma when out of gamut so the hue does not shift.
fn in_gamut(l: f32, c: f32, h: f32) -> Rgba {
    let mut chroma = c;
    for _ in 0..40 {
        let lin = oklch_linear(l, chroma, h);
        if lin.iter().all(|v| (-0.0005..=1.0005).contains(v)) {
            break;
        }
        chroma *= 0.92;
    }
    oklch(l, chroma, h)
}

/// sRGB to OKLCH (lightness, chroma, hue in degrees).
pub(crate) fn to_oklch(color: Rgba) -> (f32, f32, f32) {
    let lin = |v: f32| {
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (lin(color.r), lin(color.g), lin(color.b));
    let l_ = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m_ = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s_ = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    let l = 0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_;
    let a = 1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_;
    let b = 0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_;
    (l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inner corners follow the outer ones: a menu's rows, inset from its sides, round off with
    /// it; and a dialog's button bar, with the space above it, keeps the dialog's padding.
    #[test]
    fn surfaces_nest_their_radii_and_spacing() {
        assert_eq!(r_12() - menu_inset(), r_8());
        assert_eq!(s_8() + dialog_gap(), dialog_pad());
        assert!(dialog_w() < dialog_w_wide());
    }

    /// Places' pictures read as graphics (3:1) on the sidebar and the paper in both themes, badges
    /// too, and no two known folders share a color.
    #[test]
    fn places_read_in_both_themes() {
        for &icon in crate::place_art::PLACES {
            for (dark, p) in [(false, &LIGHT), (true, &DARK), (true, &GRAY), (true, &PURE)] {
                let colors = place_colors_in(icon, dark).expect("a place");
                for (part, color) in [("front", colors.deep), ("badge", colors.badge)] {
                    for bg in [p.surface, p.ground] {
                        assert!(
                            contrast(color, bg) >= 3.0,
                            "{icon:?} {part} dark={dark}: {:.2}",
                            contrast(color, bg)
                        );
                    }
                }
                // The white marks on it.
                assert!(contrast(hex(0xff_ffff), colors.badge) >= 3.0, "{icon:?}");
            }
        }
        let places = [
            Icon::KfHome,
            Icon::KfUser,
            Icon::KfDesktop,
            Icon::KfDownload,
            Icon::KfDocuments,
            Icon::KfPictures,
            Icon::KfMusic,
            Icon::KfVideos,
            Icon::Cloud,
            Icon::Drive,
        ];
        for dark in [false, true] {
            let fronts =
                places.map(|icon| pack(place_colors_in(icon, dark).expect("a place").deep));
            let mut unique = fronts.to_vec();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), fronts.len(), "dark={dark}");
        }
        assert!(place_colors_in(Icon::Copy, false).is_none());
    }

    /// The known folders' glyphs on the folder in the file list (#915) read as graphics (3:1)
    /// on the folder's front, small and large, which is the same in both themes; no two share a
    /// color; and only those six places have one.
    #[test]
    fn folder_glyphs_read_on_the_folder() {
        let known = [
            Icon::KfDesktop,
            Icon::KfDownload,
            Icon::KfDocuments,
            Icon::KfPictures,
            Icon::KfMusic,
            Icon::KfVideos,
        ];
        let (_, front) = folder_colors();
        let (_, _, lip) = folder_depth_colors();
        let colors = known.map(|icon| {
            let glyph = folder_glyph_color(icon).expect("a glyph color");
            for bg in [front, lip] {
                assert!(
                    contrast(glyph, bg) >= 3.0,
                    "{icon:?}: {:.2}",
                    contrast(glyph, bg)
                );
            }
            pack(glyph)
        });
        let mut unique = colors.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), colors.len());
        for other in [
            Icon::KfHome,
            Icon::KfUser,
            Icon::Cloud,
            Icon::Drive,
            Icon::Copy,
        ] {
            assert!(folder_glyph_color(other).is_none(), "{other:?}");
        }
    }

    /// Every text role meets its contrast target in both themes on both backgrounds.
    #[test]
    fn text_roles_meet_contrast_targets() {
        // Read the palettes directly instead of the global mode and accent, which other tests change concurrently.
        let shades = [
            (false, &LIGHT, 0.10),
            (true, &DARK, BLACK_SHADE.selection),
            (true, &GRAY, GRAY_SHADE.selection),
            (true, &PURE, PURE_SHADE.selection),
        ];
        for (dark, p, selection) in shades {
            for bg in [p.surface, p.ground] {
                assert!(
                    contrast(alpha(p.ink, p.a_muted), bg) >= 7.0,
                    "muted dark={dark}"
                );
                assert!(
                    contrast(alpha(p.ink, p.a_subtle), bg) >= 4.5,
                    "subtle dark={dark}"
                );
                assert!(contrast(p.signal, bg) >= 4.5, "signal dark={dark}");
            }
            assert!(contrast(p.ink, mix(p.surface, p.signal, p.a_signal_wash)) >= 9.5);
            // Selected rows: above AAA (7:1) with the dark theme's softer text too, and in the dark
            // theme plain to see on the paper (#1308).
            let selected = mix(p.surface, p.signal, p.a_selected);
            assert!(contrast(p.ink, selected) >= 7.5);
            assert!(!dark || contrast(selected, p.surface) >= 1.4);
            // A word found by a search, on a selected row.
            assert!(contrast(p.ink, mix(selected, p.signal, FOUND_WASH)) >= 4.5);
            // The neutral selection is deliberately strong (it has to show on gray paper), which
            // costs a little contrast in the dark theme: still far above AAA's 7:1.
            assert!(
                contrast(p.ink, mix(p.surface, p.ink, selection)) >= 8.5,
                "selection dark={dark}: {:.2}",
                contrast(p.ink, mix(p.surface, p.ink, selection))
            );
            assert!(contrast(p.ink, mix(p.surface, p.ink, p.a_wash_strong)) >= 9.5);
            // Folder compare badges: their text on their own wash over the paper.
            for color in [p.diff_unique, p.diff_changed] {
                let washed = mix(p.surface, color, 0.12);
                assert!(
                    contrast(color, washed) >= 4.5,
                    "compare badge dark={dark}: {:.2}",
                    contrast(color, washed)
                );
            }
            // Error InfoBar: body text stays ink, and the danger icon still reads on the fill.
            assert!(
                contrast(p.ink, p.danger_surface) >= 10.0,
                "infobar text dark={dark}"
            );
            assert!(
                contrast(p.danger, p.danger_surface) >= 3.0,
                "infobar icon dark={dark}"
            );
            // Quick Look's stage (the frame color) is darker than the card around it, and the
            // hints and counters drawn on the card read.
            assert!(
                luminance(p.ground) < luminance(p.overlay),
                "stage dark={dark}"
            );
            assert!(
                contrast(alpha(p.ink, subtle_raised(p)), p.overlay) >= 4.5,
                "subtle on card dark={dark}"
            );
            // Floating surfaces sit above the paper they cover.
            assert!(
                luminance(p.overlay) >= luminance(p.surface),
                "overlay dark={dark}"
            );
        }
    }

    /// Any accent stays legible in both themes, and text on its wash still reaches 10:1.
    #[test]
    fn any_accent_is_legible_in_both_themes() {
        let mut colors: Vec<u32> = ACCENT_PRESETS.iter().map(|&(_, c)| c).collect();
        colors.extend((0..36).map(|i| accent_from_hue(i as f32 * 10.)));
        // Extremes: black, white, pure colors, very light, very dark.
        colors.extend([
            0x000000, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0x00ffff, 0xff00ff,
            0xfff4c2, 0x10203a, 0x808080,
        ]);
        for rgb in colors {
            for palette in [&LIGHT, &DARK, &GRAY, &PURE] {
                let (signal, on) = accent_for(hex(rgb), palette);
                for bg in [palette.surface, palette.ground] {
                    assert!(
                        contrast(signal, bg) >= ACCENT_CONTRAST,
                        "{rgb:06x} as signal color is too faint: {:.2}",
                        contrast(signal, bg)
                    );
                }
                assert!(
                    contrast(on, signal) >= 4.5,
                    "{rgb:06x} text on it is too faint: {:.2}",
                    contrast(on, signal)
                );
                for (arke, least) in [(palette.a_signal_wash, 9.5), (palette.a_selected, 7.5)] {
                    let washed = mix(
                        palette.surface,
                        signal,
                        wash_strength(signal, palette, arke),
                    );
                    assert!(
                        contrast(palette.ink, washed) >= least,
                        "{rgb:06x} text on its wash is below {least}:1: {:.2}",
                        contrast(palette.ink, washed)
                    );
                }
            }
        }
    }

    /// Selected rows stand out from the paper the same with any preset accent as with Arke orange.
    #[test]
    fn accent_washes_stand_out_alike() {
        for palette in [&LIGHT, &DARK, &GRAY, &PURE] {
            for strength in [palette.a_signal_wash, palette.a_selected] {
                let arke = contrast(
                    mix(palette.surface, palette.signal, strength),
                    palette.surface,
                );
                for &(name, rgb) in &ACCENT_PRESETS {
                    let (signal, _) = accent_for(hex(rgb), palette);
                    let wash = wash_strength(signal, palette, strength);
                    let ratio = contrast(mix(palette.surface, signal, wash), palette.surface);
                    assert!(
                        (ratio - arke).abs() < 0.01,
                        "{name}: {ratio:.3} vs {arke:.3}"
                    );
                }
            }
        }
    }

    /// Text and signal colors stay legible on tinted frames.
    #[test]
    fn tinted_frames_keep_text_legible() {
        let mut tints: Vec<u32> = ACCENT_PRESETS.iter().map(|&(_, c)| c).collect();
        tints.extend((0..36).map(|i| accent_from_hue(i as f32 * 10.)));
        tints.extend([0x000000, 0xffffff, 0xff0000, 0xffff00, 0x0000ff]);
        for rgb in tints {
            for palette in [&LIGHT, &DARK, &GRAY, &PURE] {
                let bg = tint_for(hex(rgb), palette);
                let paper = tint_like(hex(rgb), palette.surface, PAPER_TINT_CHROMA);
                let ink = |a: f32| alpha(palette.ink, a);
                for under in [bg, paper] {
                    assert!(
                        contrast(ink(palette.a_muted), under) >= 7.0,
                        "{rgb:06x} muted {:.2}",
                        contrast(ink(palette.a_muted), under)
                    );
                    assert!(
                        contrast(ink(palette.a_subtle), under) >= 4.5,
                        "{rgb:06x} subtle {:.2}",
                        contrast(ink(palette.a_subtle), under)
                    );
                }
                // Default accent and every swatch, on the tinted frame.
                let accents = std::iter::once(palette.signal).chain(
                    ACCENT_PRESETS
                        .iter()
                        .map(|&(_, c)| accent_for(hex(c), palette).0),
                );
                for signal in accents {
                    assert!(
                        contrast(signal, bg) >= 4.3,
                        "{rgb:06x} signal color {:06x} on it: {:.2}",
                        pack(signal),
                        contrast(signal, bg)
                    );
                }
            }
        }
    }

    /// Acrylic's frame and paper are heavier than Mica's, and muted text on them keeps 4.5:1
    /// over a busy backdrop: mid gray, what light and dark windows behind average to once
    /// blurred, before the system's own tint (which only helps).
    #[test]
    fn acrylic_layers_keep_text_legible() {
        let backdrop = hex(0x0080_8080);
        let [paper_light, paper_dark] = PAPER_OVER_MICA;
        let themes = [
            (
                &LIGHT,
                FRAME_OVER_MICA_LIGHT,
                hex(MICA_PAPER_LIGHT),
                paper_light,
            ),
            (
                &DARK,
                BLACK_SHADE.frame_over_mica,
                hex(BLACK_SHADE.mica_paper),
                paper_dark,
            ),
            (
                &GRAY,
                GRAY_SHADE.frame_over_mica,
                hex(GRAY_SHADE.mica_paper),
                paper_dark,
            ),
        ];
        for (palette, frame_over, paper, paper_over) in themes {
            let layers = [
                ("frame", palette.ground, frame_over, ACRYLIC_FRAME_COVER),
                (
                    "tinted frame",
                    palette.ground,
                    TINTED_FRAME_OVER_MICA,
                    ACRYLIC_FRAME_COVER,
                ),
                ("paper", paper, paper_over, ACRYLIC_PAPER_COVER),
            ];
            for (name, base, over, cover) in layers {
                let heavier = acrylic_alpha(over, cover);
                assert!(heavier > over && heavier < 1., "{name}: {heavier}");
                let under = mix(backdrop, base, heavier);
                let muted = contrast(alpha(palette.ink, palette.a_muted), under);
                assert!(
                    muted >= 4.5,
                    "{name} over Acrylic, ink {:06x}: {muted:.2}",
                    pack(palette.ink)
                );
            }
        }
    }

    /// The UI font sets the family and tabular figures, so digits line up in a column (linux.do
    /// report: "202611" ended short of "202622"); fallbacks are left to DirectWrite, which picks
    /// the CJK font by the text locale.
    #[test]
    fn ui_font_sets_the_family_and_tabular_figures() {
        use gpui::Styled as _;
        let tnum = [("tnum".to_owned(), 1)];
        let mut el = gpui::div().ui_font();
        let style = el.text_style();
        assert_eq!(style.font_family, Some(ui_font()));
        assert_eq!(
            style
                .font_features
                .as_ref()
                .map(gpui::FontFeatures::tag_value_list),
            Some(&tnum[..])
        );
        assert!(style.font_fallbacks.is_none());
        let font = ui_font_at(FontWeight::NORMAL);
        assert_eq!(font.family, ui_font());
        assert_eq!(font.features.tag_value_list(), &tnum[..]);
        assert!(font.fallbacks.is_none());
    }

    /// Colors that already pass are untouched; others only change lightness, never hue.
    #[test]
    fn accents_keep_their_hue() {
        // Windows blue is just under 4.5 in the light theme, so it only darkens slightly.
        let (light, on) = accent_for(hex(0x0078d4), &LIGHT);
        assert_eq!(pack(on), 0xffffff);
        let (_, _, hue) = to_oklch(hex(0x0078d4));
        let (_, _, h_light) = to_oklch(light);
        assert!((h_light - hue).abs() < 2., "{h_light} vs {hue}");
        // Dark theme: same hue, light enough to read on the dark paper.
        let (dark, _) = accent_for(hex(0x0078d4), &DARK);
        let (_, _, h_dark) = to_oklch(dark);
        assert!((h_dark - hue).abs() < 2., "{h_dark} vs {hue}");
        assert!(contrast(dark, DARK.surface) >= ACCENT_CONTRAST);
        // A dark enough color stays unchanged in the light theme.
        let (same, _) = accent_for(hex(0x8e4ec6), &LIGHT);
        assert_eq!(pack(same), 0x8e4ec6);
    }

    /// How much the shadows darken the paper `d` px outside an element's edge, `lift` px of the
    /// shadows' offset turned away from it (0 at the sides, the offset at the top), the way the
    /// shader does it: each layer is a Gaussian blurred rectangle (sigma `blur_radius`).
    fn shadow_darkness(shadows: &[BoxShadow], d: f32, top: bool) -> f32 {
        // The shader's erf approximation.
        let erf = |x: f32| {
            let a = x.abs();
            let t = (1. + (0.278_393 + (0.230_389 + 0.078_108 * a * a) * a) * a).powi(4);
            x.signum() * (1. - 1. / t)
        };
        let clear = shadows.iter().fold(1., |clear, s| {
            let lift = if top { f32::from(s.offset.y) } else { 0. };
            let sigma = f32::from(s.blur_radius);
            let cover = f32::midpoint(
                1.,
                erf(-(d + lift) / sigma * std::f32::consts::FRAC_1_SQRT_2),
            );
            clear * (1. - s.color.a * cover)
        });
        1. - clear
    }

    /// Light floating surfaces have no drawn line at the edge (#403): at most two layers, all of
    /// them blurred, so the edge pixel is less than twice as dark as the one beside it (the old
    /// hairline was more than twice). The edge still darkens the paper enough on every side to
    /// set white apart from white, and more for higher surfaces.
    #[test]
    fn light_floating_edges_are_shadows_not_lines() {
        set_dark(false);
        let levels = [
            ("dialog", elev_3()),
            ("menu", elev_menu()),
            ("float", elev_float()),
            ("tooltip", elev_tooltip()),
        ];
        let mut above = f32::MAX;
        for (name, shadows) in &levels {
            assert!(shadows.len() <= 2, "{name}: no more layers than before");
            for s in shadows {
                assert!(!s.inset && s.spread_radius == px(0.), "{name}: no ring");
                assert!(s.blur_radius >= px(1.), "{name}: every layer is soft");
            }
            for top in [false, true] {
                let edge = shadow_darkness(shadows, 0.5, top);
                let next = shadow_darkness(shadows, 1.5, top);
                assert!(
                    edge >= 0.065,
                    "{name} (top {top}): edge {edge:.3} separates"
                );
                assert!(
                    next * 2. > edge,
                    "{name} (top {top}): {edge:.3} then {next:.3}"
                );
            }
            let side = shadow_darkness(shadows, 0.5, false);
            assert!(
                side < above,
                "{name}: lighter than the level above ({side:.3})"
            );
            above = side;
        }
    }

    /// Dark menus have no black outline (#798): a contact shadow under a wider ambient one, the
    /// shape dialogs got in #403, and a faint lit inner edge. The popup window's room for the
    /// shadow holds it: what its edge cuts off darkens by well under 1%.
    #[test]
    fn dark_menus_have_soft_shadows_and_no_outline() {
        set_dark(true);
        for style in [DarkStyle::Black, DarkStyle::Gray, DarkStyle::Pure] {
            set_dark_style(style);
            let shadows = elev_menu();
            for s in &shadows {
                assert!(
                    s.inset || s.spread_radius == px(0.),
                    "{style:?}:no ring around the menu: {s:?}"
                );
            }
            let drops: Vec<BoxShadow> = shadows.iter().filter(|s| !s.inset).cloned().collect();
            assert_eq!(drops.len(), 2, "{style:?}:contact and ambient");
            assert!(
                drops.iter().all(|s| s.blur_radius >= px(2.)),
                "{style:?}:every layer is soft"
            );
            let edge = shadows.iter().find(|s| s.inset).expect("a lit inner edge");
            assert!(edge.color.a < 0.11, "{style:?}:a faint edge");
            for (room, top) in [
                (crate::popup::SHADOW_TOP, true),
                (crate::popup::SHADOW_X, false),
            ] {
                let cut = shadow_darkness(&drops, room, top);
                assert!(cut < 0.01, "{style:?}:{cut:.4} cut off {room} px out");
            }
        }
        set_dark_style(DarkStyle::Black);
    }

    /// Pure black is #000000 from edge to edge whatever material, tint and frame are set, with
    /// menus a step above it; light and the other dark styles have what was set back at once
    /// (#2402).
    #[test]
    fn pure_black_stays_black() {
        set_mica_available(true);
        set_dark(true);
        set_dark_style(DarkStyle::Pure);
        set_tint(Some(0x008b_3a2b));
        for (name, color) in [
            ("frame", frame()),
            ("solid frame", frame_solid()),
            ("paper", paper()),
            ("surface", surface()),
        ] {
            assert_eq!((pack(color), color.a), (0, 1.), "{name}");
        }
        assert!(!mica() && !acrylic());
        assert_eq!(pack(overlay()), pack(PURE.overlay));
        assert_eq!(here_fill(), selection(), "the active tab shows on black");

        set_dark(false);
        assert!(mica() && !frame_is_paper(), "light keeps its material");
        assert_ne!(pack(ground()), pack(LIGHT.ground), "and its tint");
        set_dark(true);
        set_dark_style(DarkStyle::Black);
        set_tint(Some(0x008b_3a2b));
        assert!(mica(), "the near-black style too");
        assert_ne!(pack(ground()), pack(DARK.ground));

        set_tint(None);
        set_mica_available(false);
    }

    /// Floating layers take the background tint in the dark theme, like the sidebar (#798): the
    /// tint's hue at the overlay's own lightness, so text on menus reads as before. Without a
    /// tint, and in the light theme, the overlay is unchanged.
    #[test]
    fn dark_overlays_follow_the_background_tint() {
        set_dark(true);
        set_dark_style(DarkStyle::Black);
        set_tint(None);
        assert_eq!(pack(overlay()), pack(DARK.overlay), "no tint: unchanged");
        let rust = 0x008b_3a2b;
        set_tint(Some(rust));
        let tinted = overlay();
        assert_ne!(pack(tinted), pack(DARK.overlay));
        let (l, c, h) = to_oklch(tinted);
        let (base_l, _, _) = to_oklch(DARK.overlay);
        let (_, _, tint_h) = to_oklch(hex(rust));
        assert!((l - base_l).abs() < 0.005, "same lightness: {l} {base_l}");
        assert!(c > 0.02, "visibly tinted: {c}");
        assert!((h - tint_h).abs() < 5., "the tint's hue: {h} {tint_h}");
        set_dark(false);
        assert_eq!(pack(overlay()), pack(LIGHT.overlay), "light: unchanged");
        set_tint(None);

        // Text on a tinted overlay keeps its contrast, whatever the tint.
        let mut tints: Vec<u32> = ACCENT_PRESETS.iter().map(|&(_, c)| c).collect();
        tints.extend((0..36).map(|i| accent_from_hue(i as f32 * 10.)));
        tints.extend([0x000000, 0xffffff, 0xff0000, 0xffff00, 0x0000ff]);
        for palette in [&DARK, &GRAY] {
            for &rgb in &tints {
                let under = tinted_overlay(hex(rgb), palette);
                let subtle = contrast(alpha(palette.ink, subtle_raised(palette)), under);
                assert!(subtle >= 4.5, "{rgb:06x}: subtle {subtle:.2}");
                let muted = contrast(alpha(palette.ink, palette.a_muted), under);
                assert!(muted >= 6.0, "{rgb:06x}: muted {muted:.2}");
            }
        }
    }

    #[test]
    fn oklch_round_trips() {
        for rgb in [
            0xc2410c_u32,
            0xfb923c,
            0x0078d4,
            0x2e8b3a,
            0x808080,
            0xffffff,
        ] {
            let (l, c, h) = to_oklch(hex(rgb));
            assert_eq!(pack(oklch(l, c, h)), rgb, "{rgb:06x}");
        }
    }

    #[test]
    fn oklch_matches_reference() {
        // oklch(0.628 0.2577 29.23) is pure sRGB red.
        let red = oklch(0.627_955, 0.257_683, 29.233_885);
        assert!((red.r - 1.).abs() < 0.01 && red.g < 0.01 && red.b < 0.01);
    }

    /// A filled control shows hover and press by lightness alone: each a step further toward the
    /// paper, its hue kept, and the text on it still reads (3:1, as a control's state must).
    #[test]
    fn filled_states_step_toward_the_paper() {
        let mut colors: Vec<u32> = ACCENT_PRESETS.iter().map(|&(_, c)| c).collect();
        colors.push(ARKE_ACCENT);
        colors.extend((0..12).map(|i| accent_from_hue(i as f32 * 30.)));
        for (dark, palette) in [(false, &LIGHT), (true, &DARK), (true, &GRAY), (true, &PURE)] {
            let fills = colors
                .iter()
                .map(|&rgb| accent_for(hex(rgb), palette))
                .chain(std::iter::once((palette.danger, palette.on_signal)));
            for (fill, on) in fills {
                let hover = toward_paper(fill, dark, HOVER_SHIFT);
                let pressed = toward_paper(fill, dark, PRESSED_SHIFT);
                let [rest_l, hover_l, pressed_l] = [fill, hover, pressed].map(|c| to_oklch(c).0);
                let stepped = if dark {
                    rest_l > hover_l && hover_l > pressed_l
                } else {
                    rest_l < hover_l && hover_l < pressed_l
                };
                assert!(
                    stepped,
                    "{:06x} dark={dark}: {rest_l:.3} {hover_l:.3} {pressed_l:.3}",
                    pack(fill)
                );
                let (_, chroma, hue) = to_oklch(fill);
                for state in [hover, pressed] {
                    // A gray's hue is noise; only a colored fill has one to keep.
                    if chroma > 0.03 {
                        let (_, _, h) = to_oklch(state);
                        let turned = (h - hue).abs();
                        assert!(
                            turned.min(360. - turned) < 3.,
                            "{:06x} dark={dark}: hue {hue:.1} became {h:.1}",
                            pack(fill)
                        );
                    }
                    assert!(
                        contrast(on, state) >= 3.,
                        "{:06x} dark={dark}: text on {:06x} is {:.2}",
                        pack(fill),
                        pack(state),
                        contrast(on, state)
                    );
                }
            }
        }
    }

    /// A filled control that can't be used is a neutral fill that still shows on the paper, and
    /// the disabled ink on it reads about as it does on the paper (2:1), in every theme.
    #[test]
    fn disabled_fills_read_as_disabled() {
        for (name, p) in [
            ("light", &LIGHT),
            ("dark", &DARK),
            ("gray", &GRAY),
            ("pure black", &PURE),
        ] {
            let fill = mix(p.surface, p.ink, p.a_fill_disabled);
            assert!(
                contrast(fill, p.surface) >= 1.15,
                "{name}: the fill is {:.2} against the paper",
                contrast(fill, p.surface)
            );
            let text = alpha(p.ink, p.a_disabled);
            assert!(
                contrast(text, fill) >= 2.,
                "{name}: disabled text on the fill is {:.2}",
                contrast(text, fill)
            );
        }
    }

    /// A drive's usage bar wears the accent, and turns red only above 90% (the sidebar and Home
    /// share it).
    #[test]
    fn usage_bar_is_the_accent_until_nearly_full() {
        assert_eq!(pack(usage_fill(0.)), pack(signal()));
        assert_eq!(pack(usage_fill(USAGE_DANGER)), pack(signal()));
        assert_eq!(pack(usage_fill(0.95)), pack(danger()));
    }
}
