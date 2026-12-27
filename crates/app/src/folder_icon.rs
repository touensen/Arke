// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The icon of a folder drawn by its path, in the places that have no listing of it: the sidebar's
//! tree, the path bar's lists, the shelf and the name conflict dialog. A view that only calls
//! [`folder_icon`] shows the folder's own icon as the file list does.

use std::path::Path;
use std::rc::Rc;

use arke_core::filetype::FileKind;
use gpui::{
    AnyElement, App, Bounds, Element, ElementId, Entity, EntityId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Style, Window, div, prelude::*,
};

use crate::explorer::{file_icon, kind_icon, known_folder_icon};
use crate::media::{Favorite, MediaStore, icon_source_px};
use crate::shell::SystemIcon;
use crate::system_look;

/// The icon of the folder at `path`, `size` wide: its own (`desktop.ini`, #274, #915) once it has
/// been read, the plain folder until then and for a folder that has none.
///
/// The read is asked of the media cache in the background, under its rules (local disks only), and
/// only while the icon is on screen: a list draws rows far past what it shows, and a folder of the
/// tree can have hundreds, so one that is out of view costs no read and draws nothing.
pub(crate) fn folder_icon(
    media: &Entity<MediaStore>,
    path: impl Into<Rc<Path>>,
    size: Pixels,
) -> FolderIcon {
    FolderIcon {
        media: media.clone(),
        path: path.into(),
        size,
        asker: None,
    }
}

/// [`folder_icon`] as an element: whether it is on screen is only known once it is laid out.
pub(crate) struct FolderIcon {
    media: Entity<MediaStore>,
    path: Rc<Path>,
    size: Pixels,
    asker: Option<EntityId>,
}

impl FolderIcon {
    /// Asks for the icon as `asker` instead of the view that draws it. What one asks for in a
    /// frame replaces what it asked for before, so a popup window, which is a new view each time
    /// it opens, asks under one that stays.
    pub(crate) const fn asked_as(mut self, asker: EntityId) -> Self {
        self.asker = Some(asker);
        self
    }

    /// The icon as it is known now, having asked for it.
    fn shown(&self, window: &Window, cx: &mut App) -> AnyElement {
        let size = self.size;
        let path: &Path = &self.path;
        let asker = self.asker.unwrap_or_else(|| window.current_view());
        let px = icon_source_px(f32::from(size), window.scale_factor());
        let (own, known) = self.media.update(cx, |media, cx| {
            // A server, a phone or an archive has no desktop.ini to read.
            if arke_core::site::off_disk(path) {
                return (None, None);
            }
            let item = Favorite {
                path,
                file: false,
                chose: None,
            };
            let own = media.own_icons(asker, &[item], px, cx).pop().flatten();
            (own, media.known_folder(path))
        });
        if let Some(own) = own {
            let path = Rc::clone(&self.path);
            return div()
                .flex_none()
                .debug_selector(move || {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    format!("folder-icon own {name}")
                })
                .child(file_icon(own, size))
                .into_any_element();
        }
        let Some(kind) = known else {
            return kind_icon(FileKind::Folder, size);
        };
        // One of Windows' own folders, drawn as the file list draws it.
        system_look::icon(
            || SystemIcon::Known(kind),
            size,
            move || {
                known_folder_icon(kind, size).map_or_else(
                    || kind_icon(FileKind::Folder, size),
                    IntoElement::into_any_element,
                )
            },
        )
    }
}

impl Element for FolderIcon {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = self.size.into();
        style.size.height = self.size.into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if !window.content_mask().bounds.intersects(&bounds) {
            return None;
        }
        let mut icon = self.shown(window, cx);
        icon.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
        Some(icon)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(icon) = prepaint {
            icon.paint(window, cx);
        }
    }
}
