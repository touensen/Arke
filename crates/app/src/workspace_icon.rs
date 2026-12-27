// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A saved workspace's icon: the first letter of its name, a dot or one of a few glyphs in the
//! workspace's color, or a small picture made from an icon, a picture, a program or a shortcut
//! dropped on it. The picture itself is kept with the workspace, not where it came from: the file
//! can go, and is never changed.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use arke_core::tags::TagColor;
use arke_core::thumbs::Thumbnail;
use base64::Engine as _;
use gpui::{AnyElement, Pixels, RenderImage, SvgRenderer, div, img, prelude::*, svg};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::assets::Icon;
use crate::shell::Shell;
use crate::theme;

/// The longest side of a kept picture: an icon in the sidebar at the largest scale Windows offers
/// (500%), so it is never drawn larger than it was kept.
const PICTURE_PX: u32 = 128;

/// The glyphs offered, by the name each is saved under.
pub(crate) const GLYPHS: [(&str, Icon); 24] = [
    ("home", Icon::KfHome),
    ("folder", Icon::Folder),
    ("desktop", Icon::KfDesktop),
    ("documents", Icon::KfDocuments),
    ("pictures", Icon::KfPictures),
    ("camera", Icon::Camera),
    ("music", Icon::KfMusic),
    ("videos", Icon::KfVideos),
    ("download", Icon::KfDownload),
    ("cloud", Icon::Cloud),
    ("globe", Icon::Globe),
    ("terminal", Icon::Terminal),
    ("phone", Icon::Phone),
    ("drive", Icon::Drive),
    ("archive", Icon::Zip),
    ("link", Icon::Link),
    ("calendar", Icon::Calendar),
    ("clock", Icon::Clock),
    ("tag", Icon::Tag),
    ("brush", Icon::Brush),
    ("font", Icon::Font),
    ("bolt", Icon::Bolt),
    ("sun", Icon::Sun),
    ("lock", Icon::Lock),
];

/// What a workspace shows instead of its name's first letter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceIcon {
    /// The workspace's color alone.
    Dot,
    /// One of [`GLYPHS`], by name.
    Glyph(String),
    Picture(Picture),
}

/// A small picture as saved: a PNG in base64, and what is drawn of it, decoded once.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Picture {
    png: String,
    #[serde(skip)]
    drawn: Arc<OnceLock<Option<Arc<RenderImage>>>>,
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.png == other.png
    }
}

impl Eq for Picture {}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture")
            .field("png", &self.png.len())
            .finish_non_exhaustive()
    }
}

impl Picture {
    /// The picture kept of `source`: one with see-through parts as it is, a photo cut to a
    /// square, neither larger than [`PICTURE_PX`]. `None` when it can't be one.
    fn of(source: Thumbnail) -> Option<Self> {
        let image = image::RgbaImage::from_raw(source.width, source.height, source.rgba)?;
        let (w, h) = image.dimensions();
        let opaque = image.pixels().all(|p| p.0[3] == u8::MAX);
        let image = if opaque && w != h {
            let side = w.min(h);
            image::imageops::crop_imm(&image, (w - side) / 2, (h - side) / 2, side, side).to_image()
        } else {
            image
        };
        let longest = image.width().max(image.height());
        let image = if longest > PICTURE_PX {
            let fit = |len: u32| (len * PICTURE_PX / longest).max(1);
            let (w, h) = (fit(image.width()), fit(image.height()));
            image::imageops::resize(&image, w, h, image::imageops::FilterType::Triangle)
        } else {
            image
        };
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).ok()?;
        let kept = Self {
            png: base64::engine::general_purpose::STANDARD.encode(png.into_inner()),
            drawn: Arc::default(),
        };
        kept.decode();
        Some(kept)
    }

    /// Decodes it, so drawing it finds it ready. Called where the file is read, off the UI thread.
    pub(crate) fn decode(&self) -> Option<Arc<RenderImage>> {
        self.drawn
            .get_or_init(|| {
                let png = base64::engine::general_purpose::STANDARD
                    .decode(&self.png)
                    .ok()?;
                let image = arke_core::thumbs::load_image(&png, image::ImageFormat::Png).ok()?;
                let rgba = image.into_rgba8();
                // A hand-made file could hold anything; what Arke keeps is never larger.
                if rgba.width().max(rgba.height()) > PICTURE_PX {
                    return None;
                }
                crate::media::to_render_image(Thumbnail {
                    width: rgba.width(),
                    height: rgba.height(),
                    rgba: rgba.into_raw(),
                })
            })
            .clone()
    }
}

/// The icon made from the file at `path`: an icon file's, a program's or a shortcut's icon, or a
/// picture brought down to size. `None` for one that gives none. Reads the disk: background
/// thread.
pub(crate) fn from_file(
    fs: &dyn arke_core::Fs,
    shell: &dyn Shell,
    svg: &SvgRenderer,
    path: &Path,
) -> Option<WorkspaceIcon> {
    // Twice the size kept: a photo is cut to its short side.
    let found = crate::media::chosen::look(fs, shell, svg, path, PICTURE_PX * 2).or_else(|| {
        let ext = path.extension()?.to_string_lossy().to_lowercase();
        arke_core::filetype::has_own_icon(&ext)
            .then(|| shell.file_icon(path, PICTURE_PX))
            .flatten()
    })?;
    Picture::of(found).map(WorkspaceIcon::Picture)
}

/// Whether [`from_file`] may make an icon of `path`, by its name alone: what a drag is told over a
/// workspace, before anything is read.
pub(crate) fn may_give_icon(path: &Path) -> bool {
    let Some(ext) = path.extension() else {
        return false;
    };
    let ext = ext.to_string_lossy().to_lowercase();
    arke_core::filetype::has_own_icon(&ext)
        || crate::media::chosen::PATTERNS
            .split(';')
            .any(|pattern| pattern.strip_prefix("*.") == Some(&*ext))
}

/// The letter a workspace shows without an icon: the first of its name, as it is read (a flag or
/// a letter with its accent is one).
pub(crate) fn letter(name: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation as _;
    name.graphemes(true).next().unwrap_or("?").to_uppercase()
}

/// The color of a workspace saved before they had one of their own: always the same for one name.
pub(crate) fn color_of_name(name: &str) -> TagColor {
    let sum = name.chars().fold(0_usize, |sum, c| {
        sum.wrapping_mul(31).wrapping_add(c as usize)
    });
    TagColor::SET[sum % TagColor::SET.len()]
}

/// What the glyph `name` is called, for its tooltip and screen readers.
pub(crate) fn glyph_label(name: &str) -> String {
    match name {
        "home" => t!("home.title"),
        "folder" => t!("net.folder"),
        "desktop" => t!("place.desktop"),
        "documents" => t!("place.documents"),
        "pictures" => t!("place.pictures"),
        "camera" => t!("preview.camera"),
        "music" => t!("place.music"),
        "videos" => t!("place.videos"),
        "download" => t!("place.downloads"),
        "cloud" => t!("glyph.cloud"),
        "globe" => t!("glyph.globe"),
        "terminal" => t!("glyph.terminal"),
        "phone" => t!("glyph.phone"),
        "drive" => t!("drive.other"),
        "archive" => t!("filter.type_archive"),
        "link" => t!("glyph.link"),
        "calendar" => t!("glyph.calendar"),
        "clock" => t!("glyph.clock"),
        "tag" => t!("glyph.tag"),
        "brush" => t!("glyph.brush"),
        "font" => t!("settings.font"),
        "bolt" => t!("glyph.bolt"),
        "sun" => t!("glyph.sun"),
        "lock" => t!("glyph.lock"),
        _ => return name.to_owned(),
    }
    .into_owned()
}

/// The icon of the workspace `name`, whose color is `color`, `size` wide.
pub(crate) fn draw(
    name: &str,
    icon: Option<&WorkspaceIcon>,
    color: TagColor,
    size: Pixels,
) -> AnyElement {
    match icon {
        Some(WorkspaceIcon::Dot) => return draw_dot(color, size),
        Some(WorkspaceIcon::Picture(picture)) => {
            if let Some(image) = picture.decode() {
                return img(image)
                    .size(size)
                    .flex_none()
                    .rounded(size * 0.2)
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element();
            }
        }
        Some(WorkspaceIcon::Glyph(glyph)) => {
            if let Some((_, icon)) = GLYPHS.iter().find(|(name, _)| name == glyph) {
                return tile(color, size)
                    .child(
                        svg()
                            .path(icon.path())
                            .flex_none()
                            .size(size * 0.72)
                            .text_color(theme::surface()),
                    )
                    .into_any_element();
            }
        }
        None => {}
    }
    tile(color, size)
        .text_size(size * 0.62)
        .line_height(size)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(letter(name))
        .into_any_element()
}

/// A dot of `color` in the middle of the room of an icon.
pub(crate) fn draw_dot(color: TagColor, size: Pixels) -> AnyElement {
    div()
        .size(size)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(size * 0.62)
                .rounded(theme::R_FULL)
                .bg(theme::tag(color)),
        )
        .into_any_element()
}

/// What a letter or a glyph is on.
fn tile(color: TagColor, size: Pixels) -> gpui::Div {
    div()
        .relative()
        .size(size)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(size * 0.25)
        .bg(theme::tag(color))
        .text_color(theme::surface())
}

/// The icon of the tabs no workspace holds: an empty, dashed square, `size` wide.
pub(crate) fn draw_unsaved(size: Pixels) -> AnyElement {
    div()
        .size(size)
        .flex_none()
        .rounded(size * 0.25)
        .border_1()
        .border_dashed()
        .border_color(theme::text_muted())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(width: u32, height: u32, alpha: u8) -> Thumbnail {
        Thumbnail {
            width,
            height,
            rgba: [10, 120, 200, alpha].repeat((width * height) as usize),
        }
    }

    fn size_of(picture: &Picture) -> (i32, i32) {
        let size = picture.decode().expect("decodes").size(0);
        (size.width.0, size.height.0)
    }

    /// A photo is cut to a square and brought down; one with see-through parts keeps its shape.
    #[test]
    fn a_kept_picture_is_small() {
        let photo = Picture::of(filled(256, 171, 255)).expect("a photo");
        assert_eq!(size_of(&photo), (128, 128));
        let logo = Picture::of(filled(256, 128, 80)).expect("a logo");
        assert_eq!(size_of(&logo), (128, 64));
        let small = Picture::of(filled(32, 32, 255)).expect("an icon");
        assert_eq!(size_of(&small), (32, 32), "never made larger");
    }

    #[test]
    fn icons_are_saved_and_read_back() {
        let picture = WorkspaceIcon::Picture(Picture::of(filled(16, 16, 255)).expect("a picture"));
        for icon in [
            picture,
            WorkspaceIcon::Glyph("camera".into()),
            WorkspaceIcon::Dot,
        ] {
            let json = serde_json::to_string(&icon).unwrap();
            assert_eq!(serde_json::from_str::<WorkspaceIcon>(&json).unwrap(), icon);
        }
        // Not a picture at all: nothing to draw, and no crash.
        let broken: WorkspaceIcon = serde_json::from_str(r#"{"picture":"AAAA"}"#).unwrap();
        let WorkspaceIcon::Picture(broken) = broken else {
            panic!("a picture");
        };
        assert!(broken.decode().is_none());
    }

    #[test]
    fn the_letter_is_the_first_of_the_name() {
        assert_eq!(letter("work"), "W");
        assert_eq!(letter("婚禮"), "婚");
        assert_eq!(letter("e\u{301}t\u{e9}"), "E\u{301}");
    }

    /// Workspaces saved before they had a color keep the one they were drawn in.
    #[test]
    fn a_name_keeps_its_color() {
        for (name, color) in [
            ("Work", TagColor::Orange),
            ("Photos", TagColor::Orange),
            ("工作", TagColor::Gray),
        ] {
            assert_eq!(color_of_name(name), color, "{name}");
        }
    }

    #[test]
    fn what_gives_an_icon_goes_by_the_name() {
        for name in ["a.ico", "a.PNG", "a.exe", "a.lnk", "a.jpg"] {
            assert!(may_give_icon(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "folder"] {
            assert!(!may_give_icon(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn the_glyphs_have_names_of_their_own() {
        for (ix, (name, _)) in GLYPHS.iter().enumerate() {
            assert!(
                !GLYPHS[..ix].iter().any(|(other, _)| other == name),
                "{name}"
            );
            assert_ne!(glyph_label(name), *name, "{name} has a name to read");
        }
    }
}
