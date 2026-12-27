// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The sidebar's sections: each one's heading, which collapses the section and hides it,
//! the rows dropping in under a heading just expanded, and the menu of the sidebar's empty
//! space that brings hidden sections back (#323).

use std::rc::Rc;

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent,
    SharedString, Stateful, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::{Sidebar, SidebarAction, SidebarEvent, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::layout::Item;
use crate::layout::marks::Mark;
use crate::settings::{SettingsStore, SidebarSection};
use crate::theme;
use crate::workspace::Workspace;
use crate::workspace::arrange;
use crate::workspace::sidebar_keys::NavRow;

impl Sidebar {
    /// The rows of `section` from `start` on: just expanded by its heading, they drop in under it
    /// like a folder's in the tree.
    pub(in crate::workspace) fn drop_in(
        &self,
        section: SidebarSection,
        items: &mut Vec<AnyElement>,
        start: usize,
    ) {
        let (cued, cue) = &self.section_cue;
        if *cued != Some(section) {
            return;
        }
        let Some(t) = self.cue_progress(cue) else {
            return;
        };
        let rows: Vec<AnyElement> = items.drain(start..).collect();
        items.extend(crate::motion::drop_in(rows, t));
    }

    /// A section's heading. A click collapses the section to it or expands it again
    /// (remembered), like File Explorer's groups. The chevron at its right shows on hover, and
    /// always while collapsed so the section doesn't seem to be gone. `buttons` sit before the
    /// chevron and keep their clicks to themselves. Callers add the drops the heading takes.
    pub(super) fn section_header(
        &self,
        section: SidebarSection,
        collapsed: bool,
        buttons: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (id, title) = section_id(section);
        let (cued, cue) = &self.section_cue;
        let glyph = heading_chevron(id, collapsed, (*cued == Some(section)).then_some(cue));
        let header = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_button(title.clone())
            .a11y_open_close(!collapsed, cx.entity().downgrade(), move |this, _, cx| {
                this.toggle_section(section, cx);
            })
            .group(id)
            // Where the layout editor finds the section (`layout/marks.rs`).
            .map(|d| crate::layout::marks::mark(d, Mark::Item(Item::of_section(section))))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            // The chevron follows the title, so the heading's buttons keep the right edge and
            // line up across sections whether or not the chevron shows.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .child(section_label(id, section_icon(section), title))
                    .child(
                        div()
                            .h(theme::h_row_side())
                            .ml(-theme::s_4())
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(!collapsed, |d| {
                                d.invisible().group_hover(id, gpui::Styled::visible)
                            })
                            .child(glyph),
                    ),
            )
            .when(!buttons.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        // A click on a button doesn't collapse the section too.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(buttons),
                )
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_section(section, cx);
            }))
            // Hide it, move it among the sections, or bring back a hidden one (#323, #387,
            // #465), as a right click elsewhere on the sidebar does.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                    // Taken here, as opening the menu took it: the press is this heading's.
                    cx.stop_propagation();
                    let items = section_menu(section, cx);
                    cx.emit(SidebarEvent::OpenMenu {
                        position: e.position,
                        items,
                    });
                }),
            );
        self.nav_row(
            header,
            SharedString::from(format!("section-{id}")),
            false,
            move || heading_row(section, collapsed),
            self.workspace.clone(),
        )
    }

    /// Collapses a section or expands it again (remembered). This PC expanded again catches up
    /// with the current folder.
    pub(super) fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.section_cue.0 = Some(section);
        self.section_cue.1.fire();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.toggle_collapsed(section), cx);
        });
        cx.notify();
    }
}

/// The chevron of the heading `id`: right while `collapsed`, down while open. `cue`: it is the
/// heading last clicked, whose chevron turns while the cue plays.
pub(super) fn heading_chevron(
    id: &str,
    collapsed: bool,
    cue: Option<&crate::motion::Cue>,
) -> AnyElement {
    let turn = move |t: f32| {
        gpui::Transformation::rotate(gpui::percentage(if collapsed {
            0.25 * (1. - t)
        } else {
            0.25 * t
        }))
    };
    let glyph = svg()
        .path(Icon::ChevronRight.path())
        .flex_none()
        .size(theme::icon_sm())
        .text_color(theme::text_subtle());
    match cue.filter(|cue| cue.live_at(std::time::Instant::now())) {
        Some(cue) => glyph
            .with_animation(
                gpui::ElementId::Name(format!("{id}-chev-{}", cue.serial()).into()),
                crate::motion::fast(),
                move |s, t| s.with_transformation(turn(t)),
            )
            .into_any_element(),
        None => glyph.with_transformation(turn(1.)).into_any_element(),
    }
}

/// Section heading: its icon, then its title, a row as tall as the sidebar's rows in every
/// density. `id` names the icon's debug selector (`{id}-icon`).
pub(in crate::workspace) fn section_label(
    id: &'static str,
    icon: Icon,
    text: impl Into<SharedString>,
) -> impl IntoElement {
    let text: SharedString = text.into();
    div()
        .flex_none()
        .h(theme::h_row_side())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .px(theme::s_8())
        // Section heading (like Files): item size, semibold and full ink, so the groups read as
        // headings rather than captions; the weight alone sets them apart from the items. The
        // icon is plain and muted, so it marks the group without competing with the colored
        // place icons of the rows.
        .text_size(theme::fs_14())
        .font_weight(theme::FW_STRONG)
        .text_color(theme::text())
        .child(
            svg()
                .debug_selector(move || format!("{id}-icon"))
                .path(icon.path())
                .flex_none()
                .size(theme::icon())
                .text_color(theme::text_muted()),
        )
        .child(text)
}

/// The hairline between the tabs and the first section under them; the sections themselves have
/// none between them, their headings part them. Not part of the heading, so it takes no clicks
/// and the keyboard cursor's outline stays on the heading's row.
pub(super) fn section_rule(id: &'static str) -> AnyElement {
    div()
        .debug_selector(move || format!("{id}-rule"))
        .flex_none()
        .h(theme::side_rule_h())
        .px(theme::s_8())
        .flex()
        .items_center()
        .child(div().w_full().h(px(1.)).bg(theme::line()))
        .into_any_element()
}

/// A section heading's element id (also its debug selector and hover group) and title.
pub(super) fn section_id(section: SidebarSection) -> (&'static str, SharedString) {
    let (id, title) = match section {
        // Home has its row, not a heading.
        SidebarSection::Home => ("open-home", t!("home.title")),
        // Kept from when the heading only labelled the pinned list.
        SidebarSection::Favorites => ("pin-list-label", t!("sidebar.favorites")),
        SidebarSection::ThisPc => ("this-pc-header", t!("sidebar.this_pc")),
        SidebarSection::Network => ("network-header", t!("sidebar.network")),
        // The Shelf's row, not a heading; the name is what the menu of the empty space lists.
        SidebarSection::Shelf => ("shelf-row", t!("shelf.title")),
        // The Recycle Bin's row, not a heading, as for the Shelf.
        SidebarSection::RecycleBin => ("open-recycle", t!("recycle.title")),
    };
    (id, title.into_owned().into())
}

/// The icon before a section's title: a pin for what was pinned, a drive for This PC, a globe
/// for the network.
const fn section_icon(section: SidebarSection) -> Icon {
    match section {
        SidebarSection::Home => Icon::KfHome,
        SidebarSection::Favorites => Icon::Pin,
        SidebarSection::ThisPc => Icon::Drive,
        SidebarSection::Network => Icon::Globe,
        SidebarSection::Shelf => Icon::Shelf,
        SidebarSection::RecycleBin => Icon::Trash,
    }
}

/// What a heading does for the keyboard and screen readers: Enter collapses or expands it,
/// Shift+F10 opens its menu and Shift+Alt with Up or Down moves its section (R-2).
fn heading_row(section: SidebarSection, collapsed: bool) -> NavRow {
    NavRow {
        depth: 0,
        expanded: Some(!collapsed),
        open: Rc::new(move |this, _, cx| this.toggle_section(section, cx)),
        expand: Some(Rc::new(move |this, want, cx| {
            if want == collapsed {
                this.toggle_section(section, cx);
            }
        })),
        menu: Some(Rc::new(move |_, cx| section_menu(section, cx))),
        pin: None,
        section: Some(Item::of_section(section)),
    }
}

/// The menu of a section's heading (or Home's row, or the Shelf's): Hide, Move up and Move down
/// where it can (R-2), then the menu of the sidebar's empty space, so a hidden section can be
/// brought back from any heading (#465).
pub(in crate::workspace) fn section_menu(section: SidebarSection, cx: &App) -> Vec<SidebarRow> {
    item_menu(Item::of_section(section), cx)
}

/// [`section_menu`] for any of the sidebar's sections, the tabs too.
pub(in crate::workspace) fn item_menu(item: Item, cx: &App) -> Vec<SidebarRow> {
    let shown = arrange::sidebar_shown(cx);
    let mut items = Vec::new();
    // The Favorites heading offers the compact list that was there all along but hard to find
    // (#924, #829, #522): every favorite a row, checked while they are.
    if item == Item::Favorites
        && let Some(store) = SettingsStore::try_global(cx)
    {
        let settings = &store.read(cx).settings;
        // Not when they are and none can go back to the tiles: all are in groups, or files.
        let as_list = settings.favorites_in_list();
        if !as_list || settings.has_row_for_tiles() {
            items.push(row(
                t!("sidebar.show_all_as_list"),
                SidebarAction::FavoritesAsList(as_list),
            ));
        }
        // Desktop, Downloads and the others, taken off by mistake or long ago, come back from
        // here, where Windows has them (#1081).
        if !crate::quick_access::default_folders_missing(settings, cx).is_empty() {
            items.push(row(
                t!("sidebar.add_back_defaults"),
                SidebarAction::Layout(super::super::arrange::LayoutAction::DefaultFolders),
            ));
        }
    }
    items.extend(arrange::item_rows(item, &shown));
    items.extend(arrange::foot_row(item, cx));
    items.extend(Workspace::sidebar_space_menu(cx));
    items
}

/// Whether a section of the sidebar is hidden (#323).
pub(in crate::workspace) fn section_hidden(section: SidebarSection, cx: &App) -> bool {
    SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.is_hidden(section))
}

impl Workspace {
    /// The menu of the sidebar's empty space (#323): "Show hidden items ›" while a section is
    /// hidden and "Reset sidebar sections" while they aren't as built (R-12), then "Expand to open
    /// folder" (#416). The Recycle Bin, a section of its own since 0.13 (#1026), comes back from
    /// "Show hidden items" like the others (#308).
    pub(super) fn sidebar_space_menu(cx: &App) -> Vec<SidebarRow> {
        let mut items = arrange::area_rows(crate::layout::Area::Sidebar, cx);
        let follow =
            SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.sidebar_follow);
        items.push(row(
            t!("sidebar.follow_folder"),
            SidebarAction::ToggleFollow(follow),
        ));
        items
    }

    /// Collapses a section or expands it again. This PC expanded again catches up with the
    /// current folder.
    fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.toggle_section(section, cx));
        cx.notify();
    }
}
