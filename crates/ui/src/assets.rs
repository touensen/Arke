// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Embedded UI icons (simple SVGs drawn for this project).
//!
//! Each SVG is a single-color shape; GPUI draws it as a mask and `theme` picks the color.
//! Folders are stacked layers of those (see `explorer::kind_icon`). Places and file types are
//! pictures in full color instead ([`crate::place_art`], [`crate::file_art`]); a place's icon here
//! is the plain line menus and settings show for it.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// GPUI's asset source for Arke: the icons (`icons/<name>.svg`) and the progress ring's arcs
/// (`ring/...`).
pub struct Assets;

macro_rules! icons {
    ($($variant:ident => $name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] =
            &[$(($name, include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*];

        /// An icon, one per SVG in `assets/icons` (each variant names its file).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[expect(missing_docs, reason = "each variant is named after its SVG file")]
        pub enum Icon {
            $($variant),*
        }

        impl Icon {
            /// Its asset path, for `svg().path(...)`.
            pub const fn path(self) -> &'static str {
                match self {
                    $(Icon::$variant => concat!("icons/", $name, ".svg")),*
                }
            }
        }
    };
}

icons![
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    ArrowUp => "arrow-up",
    Refresh => "refresh",
    Bolt => "bolt",
    ChevronRight => "chevron-right",
    Drive => "drive",
    NetDrive => "net-drive",
    Close => "close",
    Plus => "plus",
    Search => "search",
    Subfolders => "subfolders",
    FolderPlus => "folder-plus",
    Cut => "cut",
    Copy => "copy",
    Paste => "paste",
    Rename => "rename",
    Trash => "trash",
    // The Recycle Bin with something in it (#2213)
    TrashFull => "trash-full",
    More => "more",
    Grip => "grip",
    Restore => "restore",
    ViewList => "view-list",
    ViewGrid => "view-grid",
    ViewColumns => "view-columns",
    ViewPhotos => "view-photos",
    // The List view (#364): names running down a column and on into the next
    ViewFlow => "view-flow",
    Split => "split",
    Density => "density",
    Preview => "preview",
    Cloud => "cloud",
    CloudLocal => "cloud-local",
    CloudPinned => "cloud-pinned",
    CloudSyncing => "cloud-syncing",
    CloudError => "cloud-error",
    // Something didn't go as asked, and can be put right (an update that isn't installed yet)
    Warning => "warning",
    // What Git or Subversion says of a file (#271): square, as the cloud's marks are round
    VersionModified => "version-modified",
    VersionAdded => "version-added",
    VersionUntracked => "version-untracked",
    VersionConflict => "version-conflict",
    Shelf => "shelf",
    // Tags (#312): the menu's; an item's, a bookmark, which is 10 by 16; and a folder's that
    // holds tagged items
    Tag => "tag",
    TagMark => "tag-mark",
    TagMarkInside => "tag-mark-inside",
    // Putting one tag on item after item
    Brush => "brush",
    // Symlink/junction badge over an item's icon (fill, frame, arrow)
    LinkBadgeFill => "link-badge-fill",
    LinkBadgeFrame => "link-badge-frame",
    LinkBadgeArrow => "link-badge-arrow",
    // The play mark on a video's thumbnail in the icons view (#481)
    PlayBadge => "play-badge",
    // Quick Look's video controls (#37); play is the badge's mark
    Pause => "pause",
    Volume => "volume",
    VolumeMuted => "volume-muted",
    Fullscreen => "fullscreen",
    FullscreenExit => "fullscreen-exit",
    TabsTop => "tabs-top",
    TabsSide => "tabs-side",
    // File icon layers
    FolderBack => "folder-back",
    FolderFront => "folder-front",
    PageLine => "page-line",
    // Glyphs of the preview's details (files' own icons are in `file_art`)
    FtArchive => "ft-archive",
    FtSheet => "ft-sheet",
    FtSlides => "ft-slides",
    // In the corner of an icon that opens choices
    Corner => "corner",
    // Known folders (favorites tiles)
    KfHome => "kf-home",
    KfUser => "kf-user",
    KfDesktop => "kf-desktop",
    KfDownload => "kf-download",
    KfDocuments => "kf-documents",
    KfPictures => "kf-pictures",
    KfMusic => "kf-music",
    KfVideos => "kf-videos",
    Folder => "folder",
    // Kinds of drives and servers, told apart by their pictures (`place_art`); as a plain line they
    // are a drive and a network drive
    DriveUsb => "drive",
    DriveStick => "drive",
    Disc => "drive",
    DiscEmpty => "drive",
    NetSftp => "net-drive",
    NetWebdav => "net-drive",
    NetFtp => "net-drive",
    // Known folders' glyphs on the folder's front in the file list (#915), solid so they read at
    // 16 px (`theme::folder_glyph_color`)
    KfGlyphDesktop => "kf-glyph-desktop",
    KfGlyphDownload => "kf-glyph-download",
    KfGlyphDocuments => "kf-glyph-documents",
    KfGlyphPictures => "kf-glyph-pictures",
    KfGlyphMusic => "kf-glyph-music",
    KfGlyphVideos => "kf-glyph-videos",
    // Large folder art (grid, preview): back panel, paper, front flap, lit edge
    FolderLgBack => "folder-lg-back",
    FolderLgPaper => "folder-lg-paper",
    FolderLgFront => "folder-lg-front",
    FolderLgLip => "folder-lg-lip",
    // Custom window buttons
    WinMin => "win-min",
    WinMax => "win-max",
    WinRestore => "win-restore",
    WinClose => "win-close",
    // Menu check mark
    Check => "check",
    Settings => "settings",
    Menu => "menu",
    Sidebar => "sidebar",
    // Settings card icons
    Theme => "theme",
    Accent => "accent",
    // Context menu
    Terminal => "terminal",
    Phone => "phone",
    Pin => "pin",
    External => "external",
    Open => "open",
    // "Open with" / "Open with <editor>" when the app's own icon can't be read
    OpenWith => "open-with",
    Zip => "zip",
    EyeOff => "eye-off",
    FileExt => "file-ext",
    Image => "image",
    Sort => "sort",
    Globe => "globe",
    Power => "power",
    Info => "info",
    // What only administrators may change (#586)
    Lock => "lock",
    // The cross on a mapped drive that isn't connected (#1972)
    Unconnected => "unconnected",
    // The UAC shield on what runs as administrator, as Windows marks it (#586): a light edge,
    // then its blue and gold quarters (see `components::uac_shield`)
    UacShieldBase => "uac-shield-base",
    UacShieldBlue => "uac-shield-blue",
    UacShieldGold => "uac-shield-gold",
    History => "history",
    Clock => "clock",
    Calendar => "calendar",
    Dimensions => "dimensions",
    Camera => "camera",
    Lens => "lens",
    Sun => "sun",
    Window => "window",
    // One metaphor per command, so no two neighbors in a menu or settings page look alike
    Undo => "undo",
    Redo => "redo",
    CopyPath => "copy-path",
    Font => "font",
    Update => "update",
    Feedback => "feedback",
    Tray => "tray",
    TabNew => "tab-new",
    TabOpen => "tab-open",
    // Dual pane: synchronized browsing, folder compare; saved workspaces
    Link => "link",
    Compare => "compare",
    Workspaces => "workspaces",
    Explorer => "explorer",
    WindowStart => "window-start",
];

impl Icon {
    /// The glyph a known folder's place icon wears on the folder's front in the file list
    /// (#915), if it has one.
    pub const fn folder_glyph(self) -> Option<Self> {
        Some(match self {
            Self::KfDesktop => Self::KfGlyphDesktop,
            Self::KfDownload => Self::KfGlyphDownload,
            Self::KfDocuments => Self::KfGlyphDocuments,
            Self::KfPictures => Self::KfGlyphPictures,
            Self::KfMusic => Self::KfGlyphMusic,
            Self::KfVideos => Self::KfGlyphVideos,
            _ => return None,
        })
    }
}

/// Progress ring track: the whole circle the arcs of [`ring_arc`] run along.
pub const RING_TRACK: &str = "ring/track.svg";
/// Arc lengths the ring is drawn with: `ring_arc` rounds to 1/RING_STEPS of a turn.
const RING_STEPS: u32 = 48;

/// Progress ring arc of `sweep` turns, clockwise from 12 o'clock. Made when first loaded (see
/// [`ring_svg`]); GPUI rasterizes each length once, and the spinner rotates the same sprite.
pub fn ring_arc(sweep: f32) -> String {
    let steps = (sweep.clamp(0., 1.) * RING_STEPS as f32).round() as u32;
    format!("ring/arc-{}.svg", steps.clamp(1, RING_STEPS))
}

/// The SVG for a [`RING_TRACK`] or [`ring_arc`] path: a 2-unit stroke of radius 7 on the 16-unit
/// grid, like the icons.
fn ring_svg(path: &str) -> Option<String> {
    let shape = if path == RING_TRACK {
        r#"<circle cx="8" cy="8" r="7"/>"#.to_owned()
    } else {
        let steps: u32 = path
            .strip_prefix("ring/arc-")?
            .strip_suffix(".svg")?
            .parse()
            .ok()?;
        if !(1..=RING_STEPS).contains(&steps) {
            return None;
        }
        if steps == RING_STEPS {
            r#"<circle cx="8" cy="8" r="7"/>"#.to_owned()
        } else {
            let turn = steps as f32 / RING_STEPS as f32;
            let angle = turn * std::f32::consts::TAU;
            let (x, y) = (8. + 7. * angle.sin(), 8. - 7. * angle.cos());
            let large = u8::from(turn > 0.5);
            format!(r#"<path d="M8 1A7 7 0 {large} 1 {x:.3} {y:.3}"/>"#)
        }
    };
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="2">{shape}</svg>"##
    ))
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.starts_with("ring/") {
            return Ok(ring_svg(path).map(|svg| Cow::Owned(svg.into_bytes())));
        }
        let name = path
            .strip_prefix("icons/")
            .and_then(|p| p.strip_suffix(".svg"));
        Ok(name.and_then(|name| {
            ICONS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, bytes)| Cow::Borrowed(*bytes))
        }))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .map(|(n, _)| SharedString::from(format!("icons/{n}.svg")))
            .filter(|p| p.starts_with(path))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The progress ring's layers load for every length it can be drawn with, and nothing else.
    #[test]
    fn ring_arcs_load_for_every_length() {
        let load = |path: &str| Assets.load(path).unwrap();
        for sweep in [0., 0.01, 0.04, 0.25, 0.5, 0.51, 0.99, 1.] {
            let path = ring_arc(sweep);
            let svg = load(&path).unwrap_or_else(|| panic!("{path}"));
            let svg = String::from_utf8_lossy(&svg);
            assert!(svg.contains(r#"viewBox="0 0 16 16""#), "{svg}");
        }
        assert_eq!(ring_arc(0.25), "ring/arc-12.svg");
        assert!(load(RING_TRACK).is_some());
        assert!(load("ring/arc-0.svg").is_none());
        assert!(load("ring/arc-49.svg").is_none());
        // More than half a turn takes the long way round.
        let long = load(&ring_arc(0.75)).unwrap();
        assert!(String::from_utf8_lossy(&long).contains("0 1 1 "));
    }

    /// Every icon is drawn on the same 16-unit grid, so icons line up at any size. A tag's
    /// bookmark is the one shape drawn at its own proportions (10 by 16), beside a name rather
    /// than in a row of icons.
    #[test]
    fn icons_share_the_16_unit_grid() {
        const OWN_SHAPE: [&str; 2] = ["tag-mark", "tag-mark-inside"];
        for (name, bytes) in ICONS {
            let svg = String::from_utf8_lossy(bytes);
            let grid = if OWN_SHAPE.contains(name) {
                r#"viewBox="0 0 10 16""#
            } else {
                r#"viewBox="0 0 16 16""#
            };
            assert!(svg.contains(grid), "{name}");
        }
    }
}
