// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The icon the user chose for a favorite (#1205): a picture, or the first icon of an icon file, a
//! program or a library. Only where the favorite is drawn; the folder it leads to isn't changed.

use std::path::Path;

use arke_core::filetype::{MAX_THUMBNAIL_SOURCE, is_svg_extension};
use arke_core::thumbs::{Thumbnail, picture_thumbnail};
use gpui::SvgRenderer;

use super::render_svg_thumbnail;
use crate::shell::Shell;

/// What the file dialog lists, `;`-separated.
pub(crate) const PATTERNS: &str =
    "*.ico;*.png;*.svg;*.jpg;*.jpeg;*.jfif;*.webp;*.gif;*.bmp;*.exe;*.dll";

/// The icon `path` gives, `px` on its longest side: a picture brought down to it, the frame an
/// icon file has for that size. `None` when it holds none Arke can draw. Reads the disk:
/// background thread.
pub(crate) fn look(
    fs: &dyn arke_core::Fs,
    shell: &dyn Shell,
    svg: &SvgRenderer,
    path: &Path,
    px: u32,
) -> Option<Thumbnail> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if matches!(&*ext, "ico" | "exe" | "dll") {
        return shell.icon_resource(path, 0, px);
    }
    if is_svg_extension(&ext) {
        let bytes = fs.read(path, MAX_THUMBNAIL_SOURCE).ok()?;
        return render_svg_thumbnail(svg, &bytes, px);
    }
    picture_thumbnail(fs, path, px, None, None).ok()?.ok()
}
