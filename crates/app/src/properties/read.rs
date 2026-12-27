// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The first read of the items, on a background thread: what they are, their drive, the
//! program that opens them and the picture at the top.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::dirsize;
use arke_core::filetype::{
    FileKind, can_thumbnail, can_video_thumbnail, file_kind, maybe_transport_stream,
    sniffed_kind, wants_system_icon, wants_type_icon,
};
use arke_core::{Entry, EntryKind};
use gpui::RenderImage;

use super::{Drive, Loaded, PhotoMeta, Row, is_drive_root, root_of};
use crate::explorer::Services;
use crate::shell::FileDetails;

/// The picture is decoded this big (device pixels).
const HERO_DECODE: u32 = 320;

/// Reads what the window shows about `targets`. Background thread.
///
/// `ready` is called with what counting needs (the rows, their details and the drive's cluster
/// size) as soon as that is read, before the slower shell calls (picture, program, places).
pub(super) fn read_items(
    services: &Services,
    targets: &[(PathBuf, bool)],
    ready: &mut dyn FnMut(&[Row], FileDetails, u64),
) -> Loaded {
    let shell = &services.shell;
    let root = targets.first().and_then(|(p, _)| root_of(p));
    let volume = root.as_deref().and_then(|r| shell.volume_info(r));
    let cluster = volume.as_ref().map_or(0, |v| v.cluster);
    let mut rows = Vec::new();
    let mut unreadable = 0;
    for (path, _) in targets {
        if is_drive_root(path) {
            rows.push(Row {
                path: path.clone(),
                entry: Entry::new(path.display().to_string(), EntryKind::Dir, 0, None, 0),
            });
            continue;
        }
        match services.fs.stat(path) {
            Ok(entry) => rows.push(Row {
                path: path.clone(),
                entry,
            }),
            Err(err) => {
                log::info!("properties: cannot read {}: {err}", path.display());
                unreadable += 1;
            }
        }
    }
    let single = (targets.len() == 1).then(|| rows.first()).flatten();
    let details = single
        .filter(|r| !is_drive_root(&r.path))
        .map_or_default(|r| shell.file_details(&r.path));
    ready(&rows, details, cluster);
    let target = single
        .filter(|r| r.entry.extension().eq_ignore_ascii_case("lnk"))
        .and_then(|r| shell.shortcut_target(&r.path))
        .map(|(target, _)| target);
    // A symbolic link or junction: where it points (`Fs::read_link`, which never follows it).
    let link_target = single
        .filter(|r| r.entry.is_link())
        .and_then(|r| services.fs.read_link(&r.path).ok());
    let app = single
        .filter(|r| !r.entry.is_dir_like())
        .and_then(|r| shell.default_app(&r.path));
    let drive = single.filter(|r| is_drive_root(&r.path)).map(|r| {
        let (free, total) = shell
            .disk_spaces(std::slice::from_ref(&r.path))
            .first()
            .map_or((0, 0), |(_, space)| *space);
        let volume = volume.clone().unwrap_or_default();
        Drive {
            label: volume.label,
            file_system: volume.file_system,
            free,
            total,
        }
    });
    // A symbolic link to a file shows what it leads to, as in the list (#1854).
    let leads_to = single
        .filter(|r| crate::media::is_file_link(&r.entry))
        .and_then(|r| crate::media::link_leads_to(shell.as_ref(), services.fs.as_ref(), &r.path))
        .map(|(path, entry)| Row { path, entry });
    let (icon, picture, photo) = leads_to
        .as_ref()
        .or(single)
        .map_or((None, false, None), |r| hero_of(services, r));
    let media = leads_to
        .as_ref()
        .or(single)
        .filter(|r| {
            !r.entry.is_dir_like()
                && !r.entry.is_cloud_placeholder()
                && r.entry.size > 0
                && !arke_core::remote::is_remote(&r.path)
                && (matches!(file_kind(&r.entry), FileKind::Video | FileKind::Audio)
                    || (maybe_transport_stream(&r.entry)
                        && sniffed_kind(services.fs.as_ref(), &r.path, &r.entry)
                            == FileKind::Video))
        })
        .and_then(|r| shell.media_details(&r.path).ok().flatten());
    let program = single
        .filter(|r| arke_core::filetype::can_read_version(&r.entry))
        .and_then(|r| shell.program_version(&r.path));
    // The mark is looked for on files that are here; a cloud file that is not is left alone.
    let blocked = single
        .filter(|r| !r.entry.is_dir_like() && !r.entry.is_cloud_placeholder())
        .is_some_and(|r| shell.is_blocked(&r.path));
    // A folder of this computer's own; never a drive, which File Explorer shares elsewhere.
    let shared = single
        .filter(|r| matches!(r.entry.kind, EntryKind::Dir) && !is_drive_root(&r.path))
        .and_then(|r| shell.network_shared(&r.path));
    let places = if single.is_some_and(|r| r.entry.is_dir_like()) {
        shell.load_places()
    } else {
        Vec::new()
    };
    Loaded {
        rows,
        unreadable,
        details,
        target,
        link_target,
        app,
        drive,
        cluster,
        icon,
        picture,
        photo,
        media,
        program,
        blocked,
        shared,
        places,
        archived: None,
    }
}

/// The big picture at the top: a photo or a frame of a video where there is one, else the icon
/// Windows has for the item. A cloud file that is not on this device is never opened for it
/// (`can_thumbnail` and `wants_system_icon` leave those out), so it gets the kind icon.
fn hero_of(services: &Services, row: &Row) -> (Option<Arc<RenderImage>>, bool, Option<PhotoMeta>) {
    let entry = &row.entry;
    if can_thumbnail(entry)
        && let Ok(bytes) = services
            .fs
            .read(&row.path, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
        && let Ok(photo) = arke_core::thumbs::decode_photo(&bytes, HERO_DECODE)
    {
        let image = crate::media::to_render_image(photo.image);
        return (
            image.clone(),
            image.is_some(),
            Some(PhotoMeta {
                width: photo.width,
                height: photo.height,
                info: photo.info,
            }),
        );
    }
    // A `.ts` file shows a frame if it is a recording (D703).
    if (can_video_thumbnail(entry)
        || (arke_core::filetype::maybe_transport_stream(entry)
            && arke_core::filetype::sniffed_kind(services.fs.as_ref(), &row.path, entry)
                == arke_core::filetype::FileKind::Video))
        && let Ok(Some(frame)) = services.shell.video_thumbnail(&row.path, HERO_DECODE)
    {
        let image = crate::media::to_render_image(frame);
        return (image.clone(), image.is_some(), None);
    }
    let thumb = if wants_system_icon(entry) {
        services
            .shell
            .file_icon(&row.path, crate::media::SYSTEM_ICON_SIZE)
    } else if wants_type_icon(entry) {
        services.shell.type_icon(entry.extension(), 0)
    } else {
        None
    };
    (thumb.and_then(crate::media::to_render_image), false, None)
}

/// What one file takes on disk: Windows' own number when it gave one, else estimated from the
/// cluster size. A cloud file that is not on this device takes nothing, whatever was asked.
pub(crate) fn on_disk_of(entry: &Entry, details: FileDetails, cluster: u64) -> u64 {
    if entry.is_cloud_placeholder() {
        return 0;
    }
    // Windows gives the bytes stored (the file's own size unless it is compressed or sparse);
    // they take whole clusters, as File Explorer shows.
    details.size_on_disk.map_or_else(
        || dirsize::file_on_disk(entry, cluster),
        |bytes| dirsize::round_to_clusters(bytes, cluster),
    )
}
