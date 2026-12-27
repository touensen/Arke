// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the window says about the items, worked out from what was read and counted: the
//! lines under the name, the facts of the General and Time cards, where the space goes.

use std::path::PathBuf;

use arke_core::dirsize::{Category, Usage};
use arke_core::format::{format_count, format_size, type_label};
use arke_core::path::{folder_of, shown_text};
use rust_i18n::t;

use super::{Counting, InfoRow, Properties, Row, SpaceView, count_usize, leaf, on_disk_of};

impl Properties {
    pub(super) fn single(&self) -> Option<&Row> {
        match (&self.loaded, self.targets.len()) {
            (Some(l), 1) => l.rows.first(),
            _ => None,
        }
    }

    pub(super) fn rows(&self) -> &[Row] {
        self.loaded.as_ref().map_or(&[], |l| l.rows.as_slice())
    }

    pub(super) fn any_folder(&self) -> bool {
        self.rows().iter().any(|r| r.entry.is_dir_like())
    }

    fn usage(&self) -> Option<&Usage> {
        self.space.as_ref().map(|s| &s.usage)
    }

    pub(super) fn is_drive(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.drive.is_some())
    }

    /// Whether the items are still being walked (only folders take a while).
    fn walking(&self) -> bool {
        self.counting == Counting::Running && self.any_folder()
    }

    /// The size text: counted so far while a folder is still being walked.
    pub(super) fn size_text(bytes: u64) -> String {
        if bytes < 1024 {
            t!("props.bytes_only", bytes = bytes).into_owned()
        } else {
            t!(
                "props.bytes",
                size = format_size(bytes),
                bytes = format_count(count_usize(bytes))
            )
            .into_owned()
        }
    }

    fn contains_text(usage: &Usage) -> String {
        t!(
            "props.contains",
            files = tn!("props.n_files", count_usize(usage.files)),
            folders = tn!("props.n_folders", count_usize(usage.folders))
        )
        .into_owned()
    }

    /// Bytes of the single file, or of everything counted so far.
    fn size_bytes(&self) -> Option<u64> {
        match self.single() {
            Some(row) if !row.entry.is_dir_like() => Some(row.entry.size),
            _ => self.usage().map(|u| u.bytes),
        }
    }

    /// The lines under the name: what it is, how big, and what is worth knowing at a glance.
    pub(super) fn summary(&self) -> Vec<String> {
        let Some(loaded) = self.loaded.as_ref() else {
            return Vec::new();
        };
        let dot = " · ";
        let mut lines = Vec::new();
        if let Some(drive) = loaded.drive.as_ref() {
            let mut parts = Vec::new();
            if !drive.file_system.is_empty() {
                parts.push(drive.file_system.clone());
            }
            if drive.total > 0 {
                parts.push(
                    t!(
                        "props.used_of",
                        used = format_size(drive.total.saturating_sub(drive.free)),
                        total = format_size(drive.total)
                    )
                    .into_owned(),
                );
            }
            lines.push(parts.join(dot));
            return lines;
        }
        let size = self.size_bytes().map(format_size);
        let more = if self.walking() { " …" } else { "" };
        if let Some(row) = self.single() {
            let mut parts = vec![type_label(&row.entry)];
            parts.extend(size.map(|s| format!("{s}{more}")));
            if let Some(photo) = loaded.photo.as_ref() {
                parts.push(format!("{} × {}", photo.width, photo.height));
                if let Some(camera) = photo.info.as_ref().and_then(|i| i.camera.clone()) {
                    parts.push(camera);
                }
            } else if let Some(media) = loaded.media.as_ref() {
                if let Some((width, height)) = media.resolution() {
                    parts.push(format!("{width} × {height}"));
                }
                if let Some(ms) = media.duration_ms {
                    parts.push(arke_core::media_info::format_duration(ms));
                }
            }
            if row.entry.is_dir_like()
                && let Some(usage) = self.usage()
            {
                parts.push(Self::contains_text(usage));
            }
            lines.push(parts.join(dot));
        } else {
            let mut parts = vec![tn!("props.items", self.targets.len()).into_owned()];
            parts.extend(size.map(|s| format!("{s}{more}")));
            lines.push(parts.join(dot));
            if let Some(usage) = self.usage().filter(|_| self.any_folder()) {
                lines.push(Self::contains_text(usage));
            }
        }
        lines
    }

    /// Where the items are: the folder all of them are in, if it is one.
    fn location_row(&self) -> Option<InfoRow> {
        let rows = self.rows();
        let folders: Option<Vec<PathBuf>> = rows.iter().map(|r| folder_of(&r.path)).collect();
        let folders = folders?;
        let first = folders.first()?;
        if folders.iter().any(|folder| folder != first) {
            return None;
        }
        let shows = self.single().map_or(first, |row| &row.path).clone();
        let text = shown_text(first);
        let row = InfoRow::link("props-location", t!("col.location"), text, Some(shows));
        Some(row)
    }

    /// The facts of the General card, then the Time card, in order.
    pub(super) fn info_rows(&self) -> Vec<InfoRow> {
        let Some(loaded) = self.loaded.as_ref() else {
            return Vec::new();
        };
        let shell = &self.services.shell;
        let mut out = Vec::new();
        let single = self.single();
        out.extend(self.location_row());
        let calculating = t!("props.calculating").into_owned();
        if loaded.drive.is_none() {
            let walking = self.walking();
            let on_disk = match single {
                Some(row) if !row.entry.is_dir_like() => {
                    Some(on_disk_of(&row.entry, loaded.details, loaded.cluster))
                }
                _ => self.usage().map(|u| u.on_disk),
            };
            let mut size_row = InfoRow::plain(
                "props-size",
                t!("col.size"),
                self.size_bytes().map_or_else(
                    || calculating.clone(),
                    |b| {
                        let mut text = Self::size_text(b);
                        if walking {
                            text.push_str(" …");
                        }
                        if self.usage().is_some_and(|u| u.partial) && !walking {
                            text = t!("props.at_least", size = text).into_owned();
                        }
                        text
                    },
                ),
            );
            size_row.stoppable = walking;
            out.push(size_row);
            if loaded.archived.is_some() {
                out.extend(self.archived_rows());
            } else {
                out.push(InfoRow::plain(
                    "props-ondisk",
                    t!("props.size_on_disk"),
                    on_disk.map_or(calculating, Self::size_text),
                ));
            }
            if self.any_folder() {
                out.push(InfoRow::plain(
                    "props-contains",
                    t!("props.contains_label"),
                    self.usage()
                        .map_or_else(|| t!("props.calculating").into_owned(), Self::contains_text),
                ));
            }
            // A picture's or video's size in pixels, and a media file's length and bitrate.
            if let Some(photo) = loaded.photo.as_ref() {
                out.push(InfoRow::plain(
                    "props-dimensions",
                    t!("preview.dimensions"),
                    format!("{} × {}", photo.width, photo.height),
                ));
            } else if let Some(media) = loaded.media.as_ref() {
                if let Some((width, height)) = media.resolution() {
                    out.push(InfoRow::plain(
                        "props-dimensions",
                        t!("preview.dimensions"),
                        format!("{width} × {height}"),
                    ));
                }
                if let Some(ms) = media.duration_ms {
                    out.push(InfoRow::plain(
                        "props-duration",
                        t!("preview.duration"),
                        arke_core::media_info::format_duration(ms),
                    ));
                }
                if let Some(bitrate) = media.bitrate {
                    out.push(InfoRow::plain(
                        "props-bitrate",
                        t!("preview.bitrate"),
                        arke_core::media_info::format_bitrate(bitrate),
                    ));
                }
            }
            if let Some(program) = loaded.program.as_ref() {
                out.extend(
                    crate::explorer::program_rows(program)
                        .map(|(key, value)| InfoRow::plain(key, t!(key), value.to_owned())),
                );
            }
        }
        if let Some(row) = single {
            let time = |t: Option<std::time::SystemTime>| t.map(|t| shell.format_time_long(t));
            if let Some(photo) = loaded
                .photo
                .as_ref()
                .and_then(|p| p.info.as_ref())
                .and_then(|i| i.taken.clone())
            {
                out.push(InfoRow::time("props-taken", t!("props.taken"), photo));
            }
            if let Some(text) = time(row.entry.created) {
                out.push(InfoRow::time("props-created", t!("col.created"), text));
            }
            if let Some(text) = time(row.entry.modified) {
                out.push(InfoRow::time("props-modified", t!("col.modified"), text));
            }
            if let Some(text) = time(loaded.details.accessed) {
                out.push(InfoRow::time("props-accessed", t!("props.accessed"), text));
            }
        }
        if loaded.unreadable > 0 {
            out.push(InfoRow::plain(
                "props-unreadable",
                String::new(),
                tn!("props.unreadable", loaded.unreadable).into_owned(),
            ));
        }
        out
    }

    /// Where the space goes: bytes per category (biggest first, none left out when empty), the
    /// biggest folders inside, and the total they are measured against.
    pub(crate) fn space_view(&self) -> Option<SpaceView> {
        let space = self.space.as_ref()?;
        // An empty folder, once counted, has nothing to break down.
        let empty = space.usage.bytes == 0 && matches!(self.counting, Counting::Done);
        // An archive says how much, not of what.
        if !self.any_folder() || empty || self.is_archived() {
            return None;
        }
        let mut categories: Vec<(Category, u64)> = Category::ALL
            .into_iter()
            .map(|c| (c, space.usage.categories[c.index()]))
            .filter(|(_, bytes)| *bytes > 0)
            .collect();
        categories.sort_by_key(|c| std::cmp::Reverse(c.1));
        Some(SpaceView {
            total: space.usage.bytes,
            categories,
            largest: space
                .largest(3)
                .into_iter()
                .map(|(path, bytes)| (leaf(&path), bytes))
                .collect(),
        })
    }
}
