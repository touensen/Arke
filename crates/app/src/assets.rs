// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The icons, from arke-ui, plus those of places, which draw a plain folder as the file list does
//! (`explorer::kind_icon`) and a drive as what it is ([`crate::drive_looks`]).

use std::path::Path;

use arke_core::archive_path::ArchivePath;
use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::remote::{RemoteUrl, Scheme};
pub(crate) use arke_ui::assets::{Assets, Icon, RING_TRACK, ring_arc};
use gpui::{
    AnyElement, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels, Styled, div, svg,
};

use crate::drive_looks::{self, DriveLook};
use crate::shell::{KnownFolder, SystemIcon};
use crate::{system_look, theme};

/// What the drive icon `visual` shows of its state: a small `mark` in `color` on a rounded patch of
/// the surface colour, over its bottom-right corner. `icon` is the size `visual` was drawn at.
fn with_badge(visual: AnyElement, icon: Pixels, mark: Icon, color: gpui::Rgba) -> AnyElement {
    let size = (icon * 0.62).max(theme::scaled_px(9.));
    let layer = |path: Icon, color: gpui::Rgba| {
        svg()
            .absolute()
            .top_0()
            .left_0()
            .size(size)
            .path(path.path())
            .text_color(color)
    };
    div()
        .relative()
        .flex_none()
        .child(visual)
        .child(
            div()
                .debug_selector(move || format!("drive-badge {mark:?}"))
                .absolute()
                .right(gpui::px(-3.))
                .bottom(gpui::px(-3.))
                .size(size)
                .child(layer(Icon::LinkBadgeFill, theme::surface()))
                .child(layer(mark, color)),
        )
        .into_any_element()
}

/// `icon` as the place `path` shows it: a drive as the kind of drive it is, a server by what it
/// speaks. Any other icon stays.
fn shown_as(path: &Path, icon: Icon) -> Icon {
    match icon {
        Icon::Drive => match drive_looks::kind(path) {
            DriveLook::Fixed => Icon::Drive,
            DriveLook::External => Icon::DriveUsb,
            DriveLook::Stick => Icon::DriveStick,
            DriveLook::Disc => Icon::Disc,
            DriveLook::EmptyDisc => Icon::DiscEmpty,
        },
        Icon::NetDrive => match RemoteUrl::from_path(path).map(|url| url.scheme) {
            Some(Scheme::Sftp) => Icon::NetSftp,
            Some(Scheme::Dav | Scheme::Davs) => Icon::NetWebdav,
            Some(Scheme::Ftp) => Icon::NetFtp,
            Some(Scheme::Mtp) | None => Icon::NetDrive,
        },
        _ => icon,
    }
}

/// The lowercase extension of the archive opened as the folder `path`, whose icon it has as in the
/// list (a zip's own, a 7z's...), drawn by [`archive_visual`]; `None` for any other folder. A look
/// at the path's first bytes for those.
pub(crate) fn archive_type(path: &Path) -> Option<String> {
    if !arke_core::archive_path::in_archive(path) {
        return None;
    }
    let place = ArchivePath::from_path(path).filter(ArchivePath::is_root)?;
    Some(
        place
            .archive()
            .extension()?
            .to_string_lossy()
            .to_lowercase(),
    )
}

/// The icon of an archive with the extension `ext` ([`archive_type`]).
pub(crate) fn archive_visual(ext: &str, size: Pixels) -> AnyElement {
    crate::explorer::typed_icon(kind_for_extension(ext), ext, size)
}

/// [`tinted`] for the place `path`, wherever it is shown: an archive opened as a folder has the
/// icon its file has in the list ([`archive_type`]); a drive is drawn as what it is, or with the
/// icon it was given in Windows, and with a lock while BitLocker has it locked or a cross while it
/// isn't connected; a server by what it speaks. With the system's icons
/// ([`crate::system_look`]) a drive has the system's, which shows all of that itself; only one
/// that isn't connected keeps Arke's, as the system isn't asked about it.
pub(crate) fn place_visual(
    path: &Path,
    icon: Icon,
    size: Pixels,
    color: impl Into<Hsla>,
) -> AnyElement {
    if let Some(ext) = archive_type(path) {
        return archive_visual(&ext, size);
    }
    let color = color.into();
    if is_drive(path, icon) && system_look::is_on() {
        let root = path.to_path_buf();
        let drive = SystemIcon::Drive(root.clone());
        return system_look::icon(
            || drive,
            size,
            move || own_place_visual(&root, icon, size, color),
        );
    }
    own_place_visual(path, icon, size, color)
}

/// Whether the place `path` shown with `icon` is a drive with an icon of the system's: not a
/// server or a share.
fn is_drive(path: &Path, icon: Icon) -> bool {
    match icon {
        Icon::Drive => true,
        // A mapped drive.
        Icon::NetDrive => {
            cfg!(windows) && RemoteUrl::from_path(path).is_none() && !arke_core::path::is_unc(path)
        }
        _ => false,
    }
}

/// [`place_visual`] as Arke draws it.
fn own_place_visual(path: &Path, icon: Icon, size: Pixels, color: Hsla) -> AnyElement {
    if !matches!(icon, Icon::Drive | Icon::NetDrive) {
        return tinted(icon, size, color);
    }
    let visual = drive_looks::own_icon(path, size)
        .unwrap_or_else(|| tinted(shown_as(path, icon), size, color));
    // The marks File Explorer has for the same: a padlock while BitLocker has it locked (#623), a
    // red cross while a mapped drive isn't connected (#1972).
    if drive_looks::is_locked(path) {
        with_badge(visual, size, Icon::Lock, theme::text())
    } else if drive_looks::is_unconnected(path) {
        with_badge(visual, size, Icon::Unconnected, theme::danger())
    } else {
        visual
    }
}

/// The known folder `icon` stands for.
const fn known_folder_of(icon: Icon) -> Option<KnownFolder> {
    match icon {
        Icon::KfUser => Some(KnownFolder::Profile),
        Icon::KfDesktop => Some(KnownFolder::Desktop),
        Icon::KfDownload => Some(KnownFolder::Downloads),
        Icon::KfDocuments => Some(KnownFolder::Documents),
        Icon::KfPictures => Some(KnownFolder::Pictures),
        Icon::KfMusic => Some(KnownFolder::Music),
        Icon::KfVideos => Some(KnownFolder::Videos),
        _ => None,
    }
}

/// What the folder `path` shows as, for [`tinted`]: an archive opened as one keeps its own icon.
pub(crate) fn folder_glyph(path: &Path) -> Icon {
    if arke_core::archive_path::is_archive_root(path) {
        Icon::Zip
    } else {
        Icon::Folder
    }
}

/// A place icon in its own colors, like the known folders in File Explorer and Files
/// ([`arke_ui::place_art`]). A plain folder is the amber folder, an archive opened as one
/// ([`folder_glyph`]) the file list's archive; any other icon is a plain line in `color`. For the
/// sidebar, Home and Ctrl+T; menus and settings keep one-color line icons. For a place whose path
/// is known, [`place_visual`].
pub(crate) fn tinted(icon: Icon, size: Pixels, color: impl Into<Hsla>) -> AnyElement {
    if icon == Icon::Folder {
        return crate::explorer::kind_icon(FileKind::Folder, size);
    }
    if icon == Icon::Zip {
        return crate::explorer::kind_icon(FileKind::Archive, size);
    }
    let color = color.into();
    let own = move || {
        crate::file_icons::place(icon, size).unwrap_or_else(|| {
            svg()
                .path(icon.path())
                .size(size)
                .flex_none()
                .text_color(color)
                .into_any_element()
        })
    };
    match known_folder_of(icon) {
        Some(folder) => system_look::icon(|| SystemIcon::Known(folder), size, own),
        None => own(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server is told by what it speaks, wherever its icon is shown; a share and a mapped drive
    /// are the same plain server, and nothing else changes.
    #[test]
    fn a_server_shows_what_it_speaks() {
        for (path, icon) in [
            ("sftp://me@nas/", Icon::NetSftp),
            ("https://nas/", Icon::NetWebdav),
            ("http://nas/", Icon::NetWebdav),
            ("ftp://nas/", Icon::NetFtp),
            (r"\\nas\media", Icon::NetDrive),
            (r"R:\", Icon::NetDrive),
        ] {
            assert_eq!(shown_as(Path::new(path), Icon::NetDrive), icon, "{path}");
        }
        assert_eq!(shown_as(Path::new(r"C:\"), Icon::Drive), Icon::Drive);
        assert_eq!(
            shown_as(Path::new("sftp://me@nas/"), Icon::Folder),
            Icon::Folder
        );
    }
}
