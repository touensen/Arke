// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The icons of places (known folders, drives, servers, phones): turns an [`Icon`] into an SVG in
//! full color, or `None` for one that is a plain line in the text color.
//!
//! Each is put together from two flat pieces of one hue, a light one behind a deep one, as the
//! folders and the file types are. The pictures are on a 24 grid in `assets/places`; their colors
//! are left open there and filled in from the theme ([`crate::theme::place_colors`]) as `{light}`,
//! `{deep}` and `{badge}`. A badge (what a server speaks, a disk on a cable) sits at the bottom
//! right, on a gap cut out of the picture so it stands clear of it on any surface.

use crate::assets::Icon;
use crate::theme::{self, PlaceColors};

macro_rules! places {
    ($($variant:ident => $name:literal),* $(,)?) => {
        /// The template of `icon`.
        const fn template(icon: Icon) -> Option<&'static str> {
            match icon {
                $(Icon::$variant => Some(include_str!(concat!("../assets/places/", $name, ".svg"))),)*
                _ => None,
            }
        }

        /// The icons that have one.
        #[cfg(test)]
        pub(crate) const PLACES: &[Icon] = &[$(Icon::$variant),*];
    };
}

places![
    KfHome => "home",
    KfUser => "user",
    KfDesktop => "desktop",
    KfDownload => "download",
    KfDocuments => "documents",
    KfPictures => "pictures",
    KfMusic => "music",
    KfVideos => "videos",
    Cloud => "cloud",
    Terminal => "terminal",
    Phone => "phone",
    Drive => "drive",
    DriveUsb => "drive-usb",
    DriveStick => "stick",
    Disc => "disc",
    DiscEmpty => "disc-empty",
    NetDrive => "server",
    NetSftp => "server-sftp",
    NetWebdav => "server-webdav",
    NetFtp => "server-ftp",
];

/// `icon` in `colors`.
#[must_use]
pub fn svg(icon: Icon, colors: PlaceColors) -> Option<String> {
    let hex = |color: gpui::Rgba| {
        let part = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        format!(
            "#{:02x}{:02x}{:02x}",
            part(color.r),
            part(color.g),
            part(color.b)
        )
    };
    Some(
        template(icon)?
            .replace("{light}", &hex(colors.light))
            .replace("{deep}", &hex(colors.deep))
            .replace("{badge}", &hex(colors.badge)),
    )
}

/// The colors `icon` is drawn in now; `None` for an icon that is no place.
#[must_use]
pub fn colors(icon: Icon) -> Option<PlaceColors> {
    template(icon)?;
    theme::place_colors(icon)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every place has a picture and colors, with nothing left open, all on the same grid.
    #[test]
    fn every_place_is_drawn_in_its_colors() {
        for &icon in PLACES {
            let colors = colors(icon).unwrap_or_else(|| panic!("{icon:?} has no colors"));
            let svg = svg(icon, colors).expect("a picture");
            assert!(!svg.contains('{'), "{icon:?}: {svg}");
            assert!(svg.contains(r#"viewBox="0 0 24 24""#), "{icon:?}");
        }
        for icon in [Icon::Copy, Icon::Folder, Icon::Trash] {
            assert!(colors(icon).is_none(), "{icon:?}");
            assert!(theme::place_colors(icon).is_none(), "{icon:?}");
        }
    }
}
