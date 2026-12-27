// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Sticking one tag on item after item (#312): the pointer carries it, in every window, until Esc,
//! a right click or another double click on the tag.
//!
//! - A press on an item puts the tag on it, or takes it off; held down and drawn over others, they
//!   get what the first one got. With the keyboard Space does it to what is selected.
//! - Everything else stays as it is: the list scrolls, a folder opens with a double click, and
//!   the tag goes along into it.
//! - All of it is one step to undo.

use std::path::PathBuf;

use arke_core::tags::{Tag, TagId};
use gpui::{
    AnyElement, App, Context, MouseButton, MouseMoveEvent, Window, anchored, div, prelude::*,
};
use rust_i18n::t;

use super::super::view::tag_marks::tag_mark;
use super::Explorer;
use crate::a11y::A11yExt as _;
use crate::explorer::ViewMode;
use crate::tags::TagStore;
use crate::theme;

/// The press drawn over the items.
pub(super) struct Stroke {
    /// The tag is put on them, not taken off.
    on: bool,
    /// The item it was last on.
    at: usize,
}

/// The tag the pointer carries.
pub(in crate::explorer) fn carried(cx: &App) -> Option<Tag> {
    let id = TagStore::try_global(cx)?.read(cx).sticking()?.tag;
    crate::tags::tags(cx).into_iter().find(|tag| tag.id == id)
}

impl Explorer {
    /// The pointer takes `tag` along; `tag` again lets go of it.
    pub(super) fn start_sticking(
        &mut self,
        tag: TagId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let again = carried(cx).is_some_and(|carried| carried.id == tag);
        self.stop_sticking(cx);
        self.close_tag_list(window, cx);
        if again {
            return;
        }
        TagStore::global(cx).update(cx, |store, cx| store.start_sticking(tag, cx));
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    /// Lets go of the tag carried; the notice says how many items were changed, and undoes it.
    /// `false` when none was.
    pub(in crate::explorer) fn stop_sticking(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tag) = carried(cx) else {
            return false;
        };
        self.tagging.stroke = None;
        let done = TagStore::global(cx).update(cx, TagStore::stop_sticking);
        if let Some((_, undo)) = done {
            self.tags_changed(undo.told(tag.id, &tag.name), undo, cx);
        }
        cx.notify();
        true
    }

    /// A press on item `ix` while a tag is carried: `true` when it was one, and no selection.
    pub(in crate::explorer) fn stick_press(
        &mut self,
        ix: usize,
        double: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tag) = carried(cx) else {
            return false;
        };
        window.focus(&self.list_focus, cx);
        let Some((path, is_dir)) = self.path_at(ix) else {
            return true;
        };
        let on = !Self::has_tag(&path, tag.id, cx);
        self.stick(&[path], on, cx);
        self.tagging.stroke = Some(Stroke { on, at: ix });
        if double && is_dir {
            // The first press of the two is taken back with this one, and it opens.
            self.tagging.stroke = None;
            self.open_index(ix, cx);
        }
        true
    }

    /// Whether the items are one below the other, so a stroke from one to another went over all
    /// between them.
    fn view_in_rows(&self) -> bool {
        self.search.mode || matches!(self.view_mode, ViewMode::Details | ViewMode::Columns)
    }

    /// The pointer moved over item `ix`.
    pub(in crate::explorer) fn stick_stroke(
        &mut self,
        ix: usize,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(stroke) = &mut self.tagging.stroke else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.tagging.stroke = None;
            return;
        }
        if stroke.at == ix {
            return;
        }
        // Those a quick stroke jumped over, too.
        let from = stroke.at;
        let (on, between) = (
            stroke.on,
            if from < ix {
                from + 1..=ix
            } else {
                ix..=from - 1
            },
        );
        stroke.at = ix;
        let paths: Vec<PathBuf> = if self.view_in_rows() {
            between.filter_map(|ix| Some(self.path_at(ix)?.0)).collect()
        } else {
            self.path_at(ix).map(|(path, _)| path).into_iter().collect()
        };
        self.stick(&paths, on, cx);
    }

    /// Space, while a tag is carried: onto what is selected, or off it when all of it has the
    /// tag. `false` when none is carried.
    pub(in crate::explorer) fn stick_selected(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tag) = carried(cx) else {
            return false;
        };
        let mut paths: Vec<PathBuf> = self.menu_targets().into_iter().map(|(p, _)| p).collect();
        if paths.is_empty() {
            let at = self.current_cursor().and_then(|ix| self.path_at(ix));
            paths.extend(at.map(|(path, _)| path));
        }
        let on = !paths.iter().all(|path| Self::has_tag(path, tag.id, cx));
        self.stick(&paths, on, cx);
        true
    }

    fn stick(&mut self, paths: &[PathBuf], on: bool, cx: &mut Context<Self>) {
        if paths.iter().any(|path| !crate::tags::can_tag(path)) {
            self.notice.text = Some(t!("tag.not_here").into_owned());
        }
        TagStore::global(cx).update(cx, |store, cx| store.stick(paths, on, cx));
        cx.notify();
    }

    fn has_tag(path: &std::path::Path, tag: TagId, cx: &App) -> bool {
        TagStore::try_global(cx).is_some_and(|store| {
            let store = store.read(cx);
            store.items().of(&arke_core::path::key(path)).contains(&tag)
        })
    }

    /// "Sticking “Later” · Esc to stop", in the corner while a tag is carried.
    pub(super) fn render_sticking(tag: &Tag, cx: &Context<Self>) -> AnyElement {
        let text = t!("tag.sticking", tag = tag.name).into_owned();
        div()
            .id("tag-sticking")
            .debug_selector(|| "tag-sticking".to_owned())
            .a11y_button(text.clone())
            .flex()
            .items_center()
            .gap(theme::s_6())
            .h(theme::s_20())
            .px(theme::s_6())
            .rounded(theme::r_4())
            .bg(theme::tag_wash(tag.color))
            .text_color(theme::text())
            .cursor_pointer()
            .hover(|s| s.opacity(0.8))
            .on_click(cx.listener(|this, _, _, cx| {
                this.stop_sticking(cx);
            }))
            .child(tag_mark(tag.color, theme::scaled_px(8.)))
            .child(text)
            .into_any_element()
    }

    /// The tag beside the pointer, over the pane.
    pub(in crate::explorer) fn render_carried_tag(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let tag = carried(cx)?;
        let at =
            window.mouse_position() + gpui::point(theme::scaled_px(12.), theme::scaled_px(12.));
        let mark = self.tagging.carries.then(|| {
            gpui::deferred(
                anchored()
                    .position(at)
                    .child(tag_mark(tag.color, theme::scaled_px(12.))),
            )
        });
        Some(
            // Over everything of the pane, and in nobody's way: it takes no press.
            div()
                .id("tag-carried")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .on_hover(cx.listener(|this, on: &bool, _, cx| {
                    this.tagging.carries = *on;
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                    this.tagging.carries = true;
                    cx.notify();
                }))
                .children(mark)
                .into_any_element(),
        )
    }
}
