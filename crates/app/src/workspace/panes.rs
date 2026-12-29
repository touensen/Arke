// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Dual pane: splitting a tab and merging two, the panes' layout, and drawing the area under the
//! title row with the divider between the panes and their shared preview.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{
    AnyElement, Context, Entity, MouseDownEvent, MouseMoveEvent, Window, div, prelude::*, px,
};

use super::sides::Spot;
use super::{DraggedTab, Tab, Workspace};
use crate::explorer::{Explorer, PaneInfo};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// Minimum width of each side in dual pane.
fn pane_min() -> gpui::Pixels {
    crate::theme::scaled_px(420.)
}

/// A split tab put together by dragging a tab onto another (`merge_tabs`): what the dragged tab
/// had of its own, so closing the split gives both tabs back (#1300).
pub(super) struct Merged {
    /// The dragged tab's id and its side.
    id: u64,
    side: gpui::EntityId,
    pinned: bool,
    name: Option<String>,
    /// The split tab took its pin from the dragged tab.
    carried: bool,
}

impl Merged {
    /// What `tab`, about to become the right side of a split tab, has of its own.
    pub(super) fn of(tab: &Tab, carried: bool) -> Self {
        Self {
            id: tab.id,
            side: tab.view().entity_id(),
            pinned: tab.pinned,
            name: tab.name.clone(),
            carried,
        }
    }

    /// The side (its view) that was a tab of its own.
    pub(super) const fn side(&self) -> gpui::EntityId {
        self.side
    }

    /// Makes `tab`, that side alone, the tab it was. Returns whether the other side had its pin
    /// from it, and loses it now.
    pub(super) fn give_back(self, tab: &mut Tab) -> bool {
        tab.id = self.id;
        tab.pinned = self.pinned;
        tab.name = self.name;
        self.carried
    }

    /// The split tab was pinned or unpinned since: that is the choice for the tab left after
    /// closing the split, and the dragged tab comes back without a pin.
    pub(super) fn repinned(&mut self) {
        self.pinned = false;
        self.name = None;
        self.carried = false;
    }
}

impl Workspace {
    /// Opens `path` beside tab `tab_ix`, on the right, as the side in use: a second pane of the
    /// tab with the tabs in the sidebar, a side of the window with a tab of its own with the
    /// tabs on top (`sides.rs`).
    pub(crate) fn split(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Self::horizontal_tabs(cx) {
            self.open_sides(tab_ix, path, window, cx);
        } else {
            self.split_tab(tab_ix, path, window, cx);
        }
    }

    /// Splits a tab into two panes, opening `path` on the right as the active side. In a pinned
    /// tab that side isn't pinned: it opens on the tab's own folder, so kept there it could never
    /// show another one (#1366).
    pub(super) fn split_tab(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_ix).is_none_or(Tab::is_split) {
            return;
        }
        let mut pane = self.make_pane(path, None, Instant::now(), window, cx);
        self.slide_in(pane.view.entity_id());
        let tab = &mut self.tabs[tab_ix];
        tab.hold_all();
        pane.free = tab.pinned;
        tab.panes.push(pane);
        tab.active_pane = 1;
        tab.pair = super::sides::Pair::default();
        self.active = tab_ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Unsplits, keeping `keep` and closing the other side, as closing a tab does: Ctrl+Shift+T
    /// brings it back as a tab of its own. Splitting and unsplitting over and over doesn't pile
    /// up tabs (#796). A split put together from two tabs comes apart into them instead (#1300).
    /// The window's two sides become one with the tabs of both, tab `tab_ix` staying in front.
    pub(super) fn unsplit(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix) else {
            return;
        };
        if !tab.is_split() {
            self.close_sides(usize::from(tab.right), window, cx);
            return;
        }
        if tab.merged.is_some() {
            self.take_apart(tab_ix, keep, window, cx);
            return;
        }
        self.close_pane(tab_ix, 1 - keep.min(1), window, cx);
    }

    /// The split button and its command, at the pane `spot`: a second folder beside it (the same
    /// one, Home in a tab without a folder), or back to one with that pane staying.
    pub(super) fn toggle_split(&mut self, spot: Spot, window: &mut Window, cx: &mut Context<Self>) {
        if self.beside(spot).is_some() {
            self.unsplit(spot.tab, spot.pane, window, cx);
            return;
        }
        let path = self
            .view_at(spot)
            .read(cx)
            .display_path()
            .map_or_else(super::home, Path::to_path_buf);
        self.split(spot.tab, path, window, cx);
    }

    /// The split button's command, for the pane in use. A page over the whole width has no button
    /// and nothing to split.
    pub(super) fn toggle_split_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.page_shown() || self.home_open() {
            self.toggle_split(self.spot_in_use(), window, cx);
        }
    }

    /// The other pane goes to the folder of the one in use, which stays in use; with one pane,
    /// it opens beside it.
    pub(super) fn same_folder_beside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_shown() {
            return;
        }
        let here = self.active_view().clone();
        let folder = here.read(cx).display_path().map(Path::to_path_buf);
        let Some(folder) = folder else {
            return;
        };
        let spot = self.spot_in_use();
        self.open_in_split(spot.tab, spot.pane, folder, window, cx);
        if let Some((tab, pane)) = self.locate(&here) {
            self.activate_pane(tab, pane, window, cx);
        }
    }

    /// Splits tab `tab_ix`, put together from two tabs (`merge_tabs`), into them again: the side
    /// that came from the dragged tab is that tab once more, right after this one, with its id,
    /// pin and name. Side `keep` is the one shown after.
    fn take_apart(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.tabs.remove(tab_ix);
        let shown = tab.panes[keep.min(1)].view.entity_id();
        let (left, right, pair) = tab.part();
        if let Some(compare) = pair.compare {
            compare.end(cx);
        }
        // A new tab takes its share again.
        self.release_tab_widths();
        self.tabs.splice(tab_ix..tab_ix, [left, right]);
        self.sort_tabs();
        self.active = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == shown))
            .unwrap_or(0);
        self.sync_locks(cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Drops tab `from` on the right half of the content area: merges it with tab `into` as a split, `from` on the right.
    /// A pinned `from` keeps its pin: the merged tab is pinned too, in the place `from` had, so
    /// closing a side later doesn't leave the pinned folder behind as an ordinary tab (#1300).
    pub(crate) fn merge_tabs(
        &mut self,
        from: usize,
        into: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == into
            || from >= self.tabs.len()
            || into >= self.tabs.len()
            || self.tabs[from].is_split()
            || self.tabs[into].is_split()
        {
            return;
        }
        let moved = self.tabs.remove(from);
        let mut into = if from < into { into - 1 } else { into };
        let carries_pin = moved.pinned && !self.tabs[into].pinned;
        let mut tab = self
            .tabs
            .remove(into)
            .join(moved, super::sides::Pair::default());
        tab.hold_all();
        tab.active_pane = 1;
        if carries_pin {
            // Back among the pinned tabs, where `from` was (they are always a prefix).
            into = from.min(self.tabs.iter().filter(|t| t.pinned).count());
        }
        self.tabs.insert(into, tab);
        self.sync_locks(cx);
        self.active = into;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Before paint, gives each pane its layout info (split, active, the other side's folder).
    pub(super) fn sync_panes(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown();
        let beside = shown.is_two();
        let split = self.drawn().is_two();
        let in_use = shown.active();
        let views: Vec<Entity<Explorer>> = shown
            .spots()
            .map(|spot| self.view_at(spot).clone())
            .collect();
        // A side showing Home (#1031), or another page, has no folder in sight to preview or to
        // send items to.
        let covered = |i: usize| {
            views
                .get(i)
                .is_some_and(|view| self.page_icon(view.entity_id()).is_some())
        };
        let ratio = self.drawn_ratio();
        let syncable = self.pair_syncable();
        let pair = self.pair();
        let (synced, comparing) = (
            syncable && pair.is_some_and(|p| p.synced),
            pair.is_some_and(|p| p.compare.is_some()),
        );
        let shared = match &views[..] {
            [left, right] if split => self.preview_beside([left, right], in_use, ratio, cx),
            _ => None,
        };
        let reserve = shared.map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let paths: Vec<Option<PathBuf>> = views
            .iter()
            .map(|view| view.read(cx).current_path().map(Path::to_path_buf))
            .collect();
        let last = views.len() - 1;
        for (i, view) in views.iter().enumerate() {
            let info = PaneInfo {
                split,
                beside,
                active: i == in_use,
                peer: if beside && !covered(1 - i.min(1)) {
                    paths[1 - i.min(1)].clone()
                } else {
                    None
                },
                synced,
                syncable,
                comparing,
                pair_toggles: beside && i == if split { last } else { in_use },
                share: match (split, i) {
                    (false, _) => 1.,
                    (true, 0) => ratio,
                    (true, _) => 1. - ratio,
                },
                reserve,
                trailing: shared.is_some() && i == last,
                preview_host: shared.filter(|_| i == in_use),
            };
            view.update(cx, |e, cx| e.set_pane_info(info, cx));
        }
        self.shared_preview = shared;
        self.note_panes_drawn(cx);
    }

    /// The preview beside `views`, the two panes of a split sharing the width at `ratio`. Split
    /// view shows one preview for the tab, at its right end, following the side `in_use`. A side
    /// in the column view previews in its own last column instead, so none is drawn then: it
    /// would only say so, in a panel taking room from the columns (#806). Nor beside a page.
    fn preview_beside(
        &self,
        views: [&Entity<Explorer>; 2],
        in_use: usize,
        ratio: f32,
        cx: &gpui::App,
    ) -> Option<crate::explorer::SharedPreview> {
        let host = views[in_use];
        let followed = host.read(cx);
        if !followed.display.preview_pane
            || followed.columns_active()
            || self.page_icon(host.entity_id()).is_some()
        {
            return None;
        }
        crate::explorer::shared_preview(
            self.last_viewport_width,
            self.panes_width_hint(),
            ratio,
            views.map(|view| view.read(cx).bare_list_width()),
            views.map(|view| view.read(cx).comfy_list_width()),
            crate::prefs::preview_width(),
            crate::prefs::preview_room(),
        )
    }

    /// The left pane's share of the width: the divider's place, but with room for both panes in
    /// a window that got narrower since.
    pub(super) fn drawn_ratio(&self) -> f32 {
        let ratio = self.pair().map_or(0.5, |pair| pair.ratio);
        let least = (super::sides::side_min() / self.panes_width_hint()).clamp(0., 0.5);
        ratio.clamp(least, 1. - least)
    }

    /// How far from the content's left edge the two panes meet: the ratio applies to what the
    /// shared preview leaves.
    pub(super) fn divider_at(&self) -> gpui::Pixels {
        (self.panes_width_hint() - self.preview_reserve()) * self.drawn_ratio()
    }

    /// The room the shared preview takes at the right end of the panes, its gap included.
    fn preview_reserve(&self) -> gpui::Pixels {
        self.shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve)
    }

    /// Tells the panes that came to the front since the last frame, and the ones now behind
    /// another tab, so what those keep up to date waits until they are back. One that went to
    /// another window hears from that one.
    fn note_panes_drawn(&mut self, cx: &mut Context<Self>) {
        let drawn = self.drawn();
        let same = drawn.spots().count() == self.panes_drawn.len()
            && drawn
                .spots()
                .zip(&self.panes_drawn)
                .all(|(spot, drawn)| self.view_at(spot).entity_id() == drawn.entity_id());
        if same {
            return;
        }
        let now: Vec<Entity<Explorer>> = drawn
            .spots()
            .map(|spot| self.view_at(spot).clone())
            .collect();
        let before = std::mem::replace(
            &mut self.panes_drawn,
            now.iter().map(Entity::downgrade).collect(),
        );
        for view in before.iter().filter_map(gpui::WeakEntity::upgrade) {
            if !now.contains(&view) && self.locate(&view).is_some() {
                view.update(cx, |e, cx| e.set_tab_behind(true, cx));
            }
        }
        for view in now {
            view.update(cx, |e, cx| e.set_tab_behind(false, cx));
        }
    }

    /// The divider between the panes moved: they share what the tab's preview leaves at that
    /// ratio, each keeping at least `pane_min()` so the top bar and columns don't get crushed.
    fn drag_pane_gutter(&mut self, x: gpui::Pixels, window: &Window, cx: &mut Context<Self>) {
        let reserve = self.preview_reserve();
        self.sidebar_is_rail();
        let width = window.viewport_size().width - theme::sidebar_width() - reserve;
        let ratio = (x - theme::sidebar_width()) / width;
        let min = (pane_min() / width).min(0.5);
        self.set_ratio(ratio.clamp(min, 1. - min), cx);
    }

    fn set_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        if let Some(pair) = self.pair_mut() {
            pair.ratio = ratio;
            cx.notify();
        }
    }

    /// The title row (search box, window buttons) over the tab's panes. The active pane draws it,
    /// with its own search box; it spans both panes of a split, so splitting doesn't move it.
    /// With the tabs in the title bar the window draws the title row (`title_bar.rs`), and the
    /// search is in each pane's path box.
    /// A side showing Home has Home's title row while it is the active one (#1031).
    pub(super) fn render_panes(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let home_row = self.home_title_row(window, cx);
        let title_row = home_row.or_else(|| {
            if Self::tabs_in_title(cx) {
                return None;
            }
            let view = self.active_view().clone();
            let title = self.title_layout.clone();
            let row = view.update(cx, |e, cx| e.render_title_row(&title, window, cx));
            // Without the sidebar's column (`theme::sidebar_gone`), the row starts with what its
            // top row had: the mark and Settings.
            if !theme::sidebar_gone() {
                return Some(row);
            }
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(Self::window_lead(cx))
                    .child(div().flex_1().min_w_0().child(row))
                    .into_any_element(),
            )
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(title_row)
            .children(self.tab_strip_under_bar(window, cx))
            .child(self.render_pane_area(window, cx))
            .into_any_element()
    }

    fn render_pane_area(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let drawn = self.drawn();
        // While the layout editor is open a split tab shows both panes, the other one faded
        // (`edit_layout.rs`): one pane bar is arranged for both, and both draw it.
        let (Some(left_at), Some(right_at)) = (drawn.get(0), drawn.get(1)) else {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.active_view().clone())
                .into_any_element();
        };
        // Zero-width divider; the hit area extends left into the gap between the two papers,
        // centered on it.
        let gap = theme::paper_gap();
        let hit = div()
            .absolute()
            .top_0()
            .bottom(gap)
            .left(-gap / 2. - theme::s_6())
            .w(theme::s_12())
            .flex()
            .items_center()
            .justify_center();
        let pill = div()
            .w(crate::theme::scaled_px(3.))
            .h(theme::s_32() + theme::s_8())
            .rounded(theme::R_FULL)
            .bg(theme::line_strong());
        let handle = Splitter::new("pane-gutter", gpui::CursorStyle::ResizeColumn)
            .round(true)
            .dragging(self.dividers.panes)
            .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.dividers.panes = true;
                cx.notify();
            }))
            // Double click resets to 50/50.
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.set_ratio(0.5, cx);
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                this.drag_pane_gutter(e.position.x, window, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if std::mem::take(&mut this.dividers.panes) {
                    cx.notify();
                }
            }))
            .render(hit, pill);
        let gutter = div().relative().w(px(0.)).h_full().child(handle);
        // The right pane's box runs on under the preview, and the preview sits on top of it.
        let shared = self.shared_preview.and_then(|shared| {
            let host = self.active_view().clone();
            let preview = host.update(cx, |e, cx| e.render_shared_preview(window, cx))?;
            Some(
                div()
                    .absolute()
                    .top_0()
                    .bottom(gap)
                    .right(gap)
                    .w(shared.width)
                    .child(preview),
            )
        });
        // A side showing Home draws it in its place; the other side stays (#1031).
        let [left, right] = [(0, left_at), (1, right_at)].map(|(side, spot)| {
            self.render_home_side(side, spot, window, cx)
                .unwrap_or_else(|| self.view_at(spot).clone().into_any_element())
        });
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(div().h_full().w(self.divider_at()).flex_none().child(left))
            .child(gutter)
            .child(self.render_split_right(self.view_at(right_at).entity_id(), right, window))
            .children(shared)
            .into_any_element()
    }

    /// The right pane, the view `id`, drawn as `right`. Just split, it slides in from the right
    /// as it fades in, already laid out (the left pane has its new width at once) and taking
    /// clicks.
    fn render_split_right(
        &self,
        id: gpui::EntityId,
        right: AnyElement,
        window: &Window,
    ) -> gpui::Div {
        let pane = div().h_full().flex_1().min_w_0().child(right);
        if self.split_cue.0 == Some(id) {
            let ease = crate::motion::ease_out;
            self.split_cue
                .1
                .slide(pane, window, ease, crate::motion::SLIDE_LG, 0.)
        } else {
            pane
        }
    }

    /// While dragging a tab over the content area, the right half is a drop zone for split view
    /// (Arc's split gesture). With the tabs on top and the window split, the side the tab isn't
    /// on is. None where the split would show nothing of it: in a window too narrow for two
    /// folders, or with a page that takes the whole width.
    pub(super) fn render_split_drop_zone(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let from = self.tab_drag.tab?;
        let into = self.active;
        let on_top = Self::horizontal_tabs(cx);
        if self.too_narrow()
            || self.tabs.get(from).is_none_or(Tab::is_split)
            || !self.can_be_beside(from)
        {
            return None;
        }
        if on_top {
            // The last tab of the window has nothing to go beside.
            if self.tabs.len() < 2 {
                return None;
            }
        } else if from == into || self.tabs[into].is_split() {
            return None;
        }
        // Exactly the paper the tab goes to (#3097): beside the preview, not over it. With one
        // side, the one it would open, whose preview follows the tab dropped there.
        let to_right = self.sides.is_none() || !self.is_right(from);
        let reserve = if self.sides.is_none() {
            let dropped = self.tabs[from].view();
            self.preview_beside([self.active_view(), dropped], 1, self.drawn_ratio(), cx)
                .map_or(px(0.), crate::explorer::SharedPreview::reserve)
        } else {
            self.preview_reserve()
        };
        let share = if to_right {
            1. - self.drawn_ratio()
        } else {
            self.drawn_ratio()
        };
        let width = (self.panes_width_hint() - reserve) * share - theme::paper_gap();
        let title = self.tabs[from].view().read(cx).tab_title();
        Some(
            div()
                .id("split-drop-zone")
                .debug_selector(|| "split-drop-zone".into())
                .absolute()
                .top(Self::top_rows_height(cx))
                .bottom(theme::paper_gap())
                .map(|zone| {
                    if to_right {
                        zone.right(theme::paper_gap() + reserve)
                    } else {
                        zone.left(theme::sidebar_width())
                    }
                })
                .w(width)
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_paper())
                .border_2()
                .border_color(theme::signal_line())
                .bg(theme::signal_wash())
                .text_color(theme::text())
                .font_weight(theme::FW_STRONG)
                .child(t!("split.drop_here", name = title).to_string())
                .drag_over::<DraggedTab>(|s, _, _, _| s.border_color(theme::signal()))
                .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                    // The tab may already have moved during the drag; use its current index.
                    let from = this.tab_drag.tab.take().unwrap_or(dragged.ix);
                    if on_top {
                        this.move_to_side(from, to_right, None, cx);
                        this.focus_active(window, cx);
                    } else {
                        this.merge_tabs(from, into, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    /// Content area width (right of the sidebar), from the last painted viewport width.
    pub(super) fn panes_width_hint(&self) -> gpui::Pixels {
        self.sidebar_is_rail();
        self.last_viewport_width - theme::sidebar_width()
    }
}
