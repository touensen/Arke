// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! An item's tags as the views draw them (#312, `explorer/tagging.rs`).
//!
//! - In rows (Details, List, the column view, search results): a small bookmark for each tag after
//!   the name, [`SHOWN`] at most, then "+2". The pointer on one lights everything else that has
//!   the tag; a click there is a click on the item. The names are written out in their place
//!   where the user turned that on.
//! - On tiles, where a look from afar is what counts: one bookmark, as large as the tile lets it
//!   be, and "+2". It does nothing under the pointer: tiles are crossed all the time.
//! - A folder lit only for what it holds gets a hollow bookmark, and how many.

use arke_core::tags::{Tag, TagColor};
use gpui::{Context, Div, Pixels, SharedString, Svg, div, prelude::*, svg};

use super::super::Explorer;
use super::super::tagging::{Holds, ItemTags};
use super::decor::Decoration;
use crate::assets::Icon;
use crate::settings::SettingsStore;
use crate::theme::{self, UiFont as _};

/// How many tags a row shows; the others are counted.
const SHOWN: usize = 3;

/// A bookmark is this much taller than wide.
const TALL: f32 = 1.6;

/// How wide a bookmark is in a row.
fn mark_w() -> Pixels {
    theme::scaled_px(8.)
}

fn bookmark(icon: Icon, color: TagColor, width: Pixels) -> Svg {
    svg()
        .path(icon.path())
        .flex_none()
        .w(width)
        .h(width * TALL)
        .text_color(theme::tag(color))
}

/// A tag's bookmark, `width` wide.
pub(in crate::explorer) fn tag_mark(color: TagColor, width: Pixels) -> Svg {
    bookmark(Icon::TagMark, color, width)
}

/// "+2": the tags there is no room for.
fn more(count: usize) -> Div {
    div()
        .flex_none()
        .ui_font()
        .text_size(theme::fs_11())
        .text_color(theme::text_muted())
        .child(format!("+{count}"))
}

/// A tag's name written out, on a wash of its color.
fn named(name: &str, color: TagColor) -> Div {
    div()
        .flex_none()
        .max_w(theme::width_for_text(96.))
        .px(theme::s_6())
        .rounded(theme::r_4())
        .bg(theme::tag_wash(color))
        .ui_font()
        .text_size(theme::fs_11())
        .text_color(theme::text())
        .truncate()
        .child(SharedString::from(name.to_owned()))
}

/// The hollow bookmark of a folder that holds tagged items, and how many.
fn holds_mark(holds: &Holds, room: bool) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(theme::s_4())
        .ui_font()
        .text_size(theme::fs_11())
        .text_color(theme::text_muted())
        .whitespace_nowrap()
        .child(bookmark(Icon::TagMarkInside, holds.color, mark_w()))
        .child(holds.text(room))
}

/// How much wider a row's name is with `tags` after it ([`Explorer::row_tags`]), the gap before
/// them too: for the List view, whose columns are as wide as their names. `names`: the tags' names
/// are written out; `text` measures a text at the size they are drawn.
pub(in crate::explorer) fn row_tags_width(
    tags: &[&Tag],
    names: bool,
    text: impl Fn(&str) -> Pixels,
) -> Pixels {
    if tags.is_empty() {
        return Pixels::ZERO;
    }
    let shown = tags.iter().take(SHOWN);
    let (marks, gap) = if names {
        let cap = theme::width_for_text(96.);
        let pills = shown.map(|tag| text(&tag.name).min(cap) + theme::s_6() * 2.);
        (pills.fold(Pixels::ZERO, |sum, w| sum + w), theme::s_4())
    } else {
        let one = mark_w() + theme::s_2() * 2.;
        (one * shown.len() as f32, theme::s_2())
    };
    let left = tags.len().saturating_sub(SHOWN);
    let more = if left > 0 {
        text(&format!("+{left}")) + gap
    } else {
        Pixels::ZERO
    };
    let count = tags.len().min(SHOWN);
    theme::s_6() + marks + gap * count.saturating_sub(1) as f32 + more
}

impl Explorer {
    /// What an item's row shows of tags, after its name. `room`: enough for a folder to name the
    /// tag it holds items of.
    pub(in crate::explorer) fn row_tags(
        decor: &Decoration,
        room: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let ItemTags { tags, holds, .. } = decor.tags();
        if tags.is_empty() && holds.is_none() {
            return None;
        }
        let names = SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.tag_names);
        let marks = tags.iter().take(SHOWN).enumerate().map(|(nth, tag)| {
            let id = tag.id;
            let mark = if names {
                named(&tag.name, tag.color).into_any_element()
            } else {
                // Wider than the bookmark, so it is easy to rest on.
                div()
                    .px(theme::s_2())
                    .py(theme::s_4())
                    .child(tag_mark(tag.color, mark_w()))
                    .into_any_element()
            };
            div()
                .id(("tag-mark", nth))
                .debug_selector(move || format!("tag-mark-{nth}"))
                .flex_none()
                .child(mark)
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    this.point_at_tag(id, *over, cx);
                }))
        });
        let left = tags.len().saturating_sub(SHOWN);
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(if names { theme::s_4() } else { theme::s_2() })
                .children(marks)
                .when(left > 0, |d| d.child(more(left)))
                .children(holds.as_ref().map(|holds| holds_mark(holds, room))),
        )
    }

    /// How wide a bookmark is on tiles whose icon is `icon` wide: larger on larger ones.
    fn tile_mark_w(icon: Pixels, most: Pixels) -> Pixels {
        (icon / 7.).clamp(mark_w(), most)
    }

    /// A tile's bookmark, `width` wide, and how many more tags there are.
    fn one_tag(decor: &Decoration, width: Pixels) -> Option<Div> {
        let tags = &decor.tags().tags;
        let first = tags.first()?;
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .child(tag_mark(first.color, width))
                .when(tags.len() > 1, |d| d.child(more(tags.len() - 1))),
        )
    }

    /// The bookmark in front of a tile's name, the count of the others below it: together no
    /// taller than two lines of the name. The gap before the name goes with the bookmark's size,
    /// so small tiles keep their room for the name.
    pub(super) fn tile_tag(decor: &Decoration, icon: Pixels) -> Option<Div> {
        let width = Self::tile_mark_w(icon, theme::s_16());
        Self::one_tag(decor, width).map(|tag| {
            tag.flex_col()
                .pr(width / 3.)
                .line_height(gpui::relative(theme::LH_TIGHT))
                .whitespace_nowrap()
        })
    }

    /// The bookmark in the corner of a tile that is all picture, and what a folder there holds, on
    /// a surface of its own like the other marks there.
    pub(super) fn picture_tag(decor: &Decoration, icon: Pixels) -> Option<Div> {
        let width = Self::tile_mark_w(icon, theme::s_20());
        let own = Self::one_tag(decor, width).map(|tag| tag.gap(theme::s_2()));
        let holds = decor.tags().holds.as_ref();
        if own.is_none() && holds.is_none() {
            return None;
        }
        Some(
            div()
                .flex()
                .items_center()
                .gap(theme::s_6())
                .px(theme::s_4())
                .py(theme::s_2())
                .rounded(theme::r_4())
                .bg(theme::overlay())
                .shadow(theme::elev_tooltip())
                .children(own)
                .children(holds.map(|holds| holds_mark(holds, false))),
        )
    }

    /// What a tile says at its icon's bottom of the tagged items its folder holds.
    pub(super) fn tile_holds(decor: &Decoration) -> Option<Div> {
        decor.tags().holds.as_ref().map(|holds| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(theme::s_2())
                .flex()
                .justify_center()
                .child(
                    holds_mark(holds, false)
                        .px(theme::s_6())
                        .rounded(theme::r_4())
                        .bg(theme::overlay()),
                )
        })
    }
}
