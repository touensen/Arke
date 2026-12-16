//! Settings › Browsing › View and sort and Details view: the view and sort of folders that don't
//! remember their own, the folders' own views, and the details columns.

use std::borrow::Cow;

use gpui::{AnyElement, App, ClickEvent, Context, SharedString, div, prelude::*};
use rust_i18n::t;

use super::rows::{card, choice, set, sub_row, switch, text_button, wrapping_card};
use super::{Page, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{IconSize, ViewMode};
use crate::keynav::KeyStop as _;
use crate::settings::{FolderOrder, Settings, SortBy};
use crate::theme;

/// What a folder can open in, as the default view offers it: the view, and for icons their size
/// (#477). Stored as the two settings `default_view` and `default_icon_size`, so a file written
/// before the sizes were offered reads the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum DefaultView {
    Details,
    /// The List view (#364).
    List,
    Icons(IconSize),
    Columns,
    /// The photo wall (#289), its pictures at the icon size's width.
    Photos,
}

impl DefaultView {
    /// What `s` holds: icons at a size that isn't one of the four named ones (a file edited by
    /// hand) matches no option.
    pub(in crate::workspace) const fn of(s: &Settings) -> Self {
        match s.default_view {
            ViewMode::Details => Self::Details,
            ViewMode::List => Self::List,
            ViewMode::Icons => Self::Icons(s.default_icon_size),
            ViewMode::Columns => Self::Columns,
            ViewMode::Photos => Self::Photos,
        }
    }

    /// Stores the pick. Details, List, Columns and Photos leave the icon size as it was, so it
    /// comes back when icons are picked again.
    pub(in crate::workspace) const fn store(self, s: &mut Settings) {
        match self {
            Self::Details => s.default_view = ViewMode::Details,
            Self::List => s.default_view = ViewMode::List,
            Self::Icons(size) => {
                s.default_view = ViewMode::Icons;
                s.default_icon_size = size;
            }
            Self::Columns => s.default_view = ViewMode::Columns,
            Self::Photos => s.default_view = ViewMode::Photos,
        }
    }
}

/// The views a folder can open in.
pub(super) fn default_view_options() -> [(DefaultView, Cow<'static, str>); 8] {
    [
        (DefaultView::Details, t!("settings.view_details")),
        (DefaultView::List, t!("view.list")),
        (
            DefaultView::Icons(IconSize::EXTRA_LARGE),
            t!("menu.view_icons_xl"),
        ),
        (
            DefaultView::Icons(IconSize::LARGE),
            t!("settings.view_icons"),
        ),
        (
            DefaultView::Icons(IconSize::MEDIUM),
            t!("menu.view_icons_medium"),
        ),
        (
            DefaultView::Icons(IconSize::SMALL),
            t!("menu.view_icons_small"),
        ),
        (DefaultView::Columns, t!("settings.view_columns")),
        (DefaultView::Photos, t!("settings.view_photos")),
    ]
}

pub(super) fn default_view(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::ViewList,
        t!("settings.default_view"),
        None,
        choice(
            "default-view",
            &default_view_options(),
            DefaultView::of(p.s),
            |st, v| v.store(st),
            p.ui,
        ),
    )
}

/// The columns a folder can be sorted by.
pub(super) fn sort_by_options() -> [(SortBy, Cow<'static, str>); 5] {
    [
        (SortBy::Name, t!("col.name")),
        (SortBy::Modified, t!("col.modified")),
        (SortBy::Type, t!("col.type")),
        (SortBy::Size, t!("col.size")),
        (SortBy::Created, t!("col.created")),
    ]
}

/// The sort, with its direction and where folders go on lines under it.
pub(super) fn sort_by(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    let s = p.s;
    card(
        Icon::Sort,
        t!("settings.sort_by"),
        // With per-folder memory on, the default reaches folders, not tabs
        Some(if s.remember_folder_views {
            t!("settings.sort_by_desc_folders")
        } else {
            t!("settings.sort_by_desc")
        }),
        choice(
            "sort-by",
            &sort_by_options(),
            s.sort_by,
            |st, v| st.sort_by = v,
            p.ui,
        ),
    )
}

/// Up or down (`sort_descending`).
pub(super) fn direction_options() -> [(bool, Cow<'static, str>); 2] {
    [
        (false, t!("settings.ascending")),
        (true, t!("settings.descending")),
    ]
}

pub(super) fn sort_direction(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row(
        t!("settings.sort_direction"),
        choice(
            "sort-direction",
            &direction_options(),
            p.s.sort_descending,
            |st, v| st.sort_descending = v,
            p.ui,
        ),
    )
}

/// The "Folders" dropdown's options (#499): before files (File Explorer), always first, mixed.
pub(super) fn folder_order_options() -> [(FolderOrder, Cow<'static, str>); 3] {
    [
        (FolderOrder::First, t!("settings.folders_first")),
        (
            FolderOrder::AlwaysFirst,
            t!("settings.folders_always_first"),
        ),
        (FolderOrder::Mixed, t!("settings.folders_mixed")),
    ]
}

pub(super) fn folder_order(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row(
        t!("settings.folders"),
        choice(
            "folders",
            &folder_order_options(),
            p.s.folders,
            |st, v| st.folders = v,
            p.ui,
        ),
    )
}

/// "Remember view for each folder": the switch, and next to it a way to forget every folder.
/// The button only shows while something is remembered, so pressing it visibly does something.
pub(super) fn folder_views(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let remembered = crate::folder_views::FolderViewStore::global(cx)
        .read(cx)
        .len();
    let reset = if remembered > 0 {
        text_button(
            "reset-folder-views",
            t!("settings.folder_views_reset"),
            |_: &ClickEvent, _, cx: &mut App| {
                let store = crate::folder_views::FolderViewStore::global(cx);
                store.update(cx, crate::folder_views::FolderViewStore::clear);
            },
        )
    } else {
        div()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(t!("settings.folder_views_none").to_string())
            .into_any_element()
    };
    card(
        Icon::Folder,
        t!("settings.folder_views"),
        Some(t!("settings.folder_views_desc")),
        div()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .child(reset)
            .child(switch("folder-views", p.s.remember_folder_views, |st| {
                st.remember_folder_views = !st.remember_folder_views;
            }))
            .into_any_element(),
    )
}

pub(super) fn columns(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    wrapping_card(
        "columns-card",
        Icon::ViewColumns,
        t!("settings.columns"),
        Some(t!("settings.columns_desc")),
        column_toggles(p.s),
    )
}

/// Short or full dates, each with the time now written that way.
pub(super) fn dates_options() -> [(bool, Cow<'static, str>); 2] {
    [
        (false, crate::prefs::dates_label(false)),
        (true, crate::prefs::dates_label(true)),
    ]
}

pub(super) fn dates(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Info,
        t!("settings.dates"),
        None,
        choice(
            "dates",
            &dates_options(),
            p.s.full_dates,
            |st, v| st.full_dates = v,
            p.ui,
        ),
    )
}

/// 1024 or 1000 bytes to a kilobyte.
pub(super) fn size_units_options() -> [(bool, Cow<'static, str>); 2] {
    [
        (false, t!("settings.size_units_binary")),
        (true, t!("settings.size_units_decimal")),
    ]
}

pub(super) fn size_units(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Dimensions,
        t!("settings.size_units"),
        None,
        choice(
            "size-units",
            &size_units_options(),
            p.s.decimal_sizes,
            |st, v| st.decimal_sizes = v,
            p.ui,
        ),
    )
}

pub(super) fn kb_sizes(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Dimensions,
        t!("settings.kb_sizes"),
        Some(t!("settings.kb_sizes_desc")),
        switch("kb-sizes", p.s.kb_sizes, |st| st.kb_sizes = !st.kb_sizes),
    )
}

pub(super) fn group_rows(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::ViewList,
        t!("settings.group_rows"),
        Some(t!("settings.group_rows_desc")),
        switch("group-rows", p.s.group_rows, |st| {
            st.group_rows = !st.group_rows;
        }),
    )
}

pub(super) fn details_tree(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Subfolders,
        t!("settings.details_tree"),
        Some(t!("settings.details_tree_desc")),
        switch("details-tree", p.s.details_tree, |st| {
            st.details_tree = !st.details_tree;
        }),
    )
}

/// Visible columns: independently toggled chips (accent colored when on). The header's right-click
/// menu flips the same settings.
fn column_toggles(s: &Settings) -> AnyElement {
    use crate::prefs::Col;
    let chip = |col: Col| {
        let on = col.enabled_in(s);
        div()
            .id(("col-chip", col as usize))
            .a11y_toggle(col.label().into_owned(), on)
            .key_stop()
            .h(theme::s_24())
            .px(theme::s_12())
            .flex()
            .items_center()
            .rounded(theme::R_FULL)
            .border_1()
            .cursor_pointer()
            .text_size(theme::fs_12())
            .when(on, |d| {
                d.bg(theme::signal_wash())
                    .border_color(theme::signal_line())
                    .text_color(theme::text())
            })
            .when(!on, |d| {
                d.border_color(theme::line_strong())
                    .text_color(theme::text_subtle())
                    .hover(|s| s.bg(theme::wash()))
            })
            .child(SharedString::from(col.label().into_owned()))
            .on_click(move |_, _, cx| {
                set(cx, |st| {
                    if let Some(on) = col.setting(st) {
                        *on = !*on;
                    }
                });
            })
    };
    div()
        .debug_selector(|| "column-chips".to_owned())
        .flex()
        .flex_wrap()
        .justify_end()
        .gap(theme::s_6())
        .children(
            Col::ALL
                .into_iter()
                .filter(|c| Col::MOVABLE.contains(c))
                .map(chip),
        )
        .into_any_element()
}

#[cfg(test)]
mod folder_order_tests {
    use super::*;

    /// #499: the Folders dropdown has three choices, each with its own words and value.
    #[test]
    fn the_folders_dropdown_has_three_options() {
        let options = folder_order_options();
        let values: Vec<FolderOrder> = options.iter().map(|(v, _)| *v).collect();
        assert_eq!(
            values,
            [
                FolderOrder::First,
                FolderOrder::AlwaysFirst,
                FolderOrder::Mixed
            ]
        );
        let mut labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
        assert!(labels.iter().all(|l| !l.is_empty()));
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), 3, "three different labels");
    }
}

#[cfg(test)]
mod default_view_tests {
    use super::*;

    /// #477: the default view offers Details, the four icon sizes and Columns, and stores a pick
    /// in the two settings the file always had room for.
    #[test]
    fn the_default_view_offers_every_icon_size_and_stores_in_two_settings() {
        let options = default_view_options();
        let values: Vec<DefaultView> = options.iter().map(|(v, _)| *v).collect();
        assert_eq!(
            values,
            [
                DefaultView::Details,
                DefaultView::List,
                DefaultView::Icons(IconSize::EXTRA_LARGE),
                DefaultView::Icons(IconSize::LARGE),
                DefaultView::Icons(IconSize::MEDIUM),
                DefaultView::Icons(IconSize::SMALL),
                DefaultView::Columns,
                DefaultView::Photos,
            ]
        );
        let mut labels: Vec<String> = options.iter().map(|(_, l)| l.to_string()).collect();
        assert!(labels.iter().all(|l| !l.is_empty()));
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), 8, "eight different labels");
        // The List view (#364) leaves the icon size as it was.
        let mut s = Settings::default();
        DefaultView::Icons(IconSize::MEDIUM).store(&mut s);
        DefaultView::List.store(&mut s);
        assert_eq!(
            (s.default_view, s.default_icon_size),
            (ViewMode::List, IconSize::MEDIUM)
        );
        assert_eq!(DefaultView::of(&s), DefaultView::List);
        // The photo wall keeps the icon size too.
        let mut s = Settings::default();
        DefaultView::Icons(IconSize::SMALL).store(&mut s);
        DefaultView::Photos.store(&mut s);
        assert_eq!(
            (s.default_view, s.default_icon_size),
            (ViewMode::Photos, IconSize::SMALL)
        );
        assert_eq!(DefaultView::of(&s), DefaultView::Photos);

        let mut s = Settings::default();
        DefaultView::Icons(IconSize::MEDIUM).store(&mut s);
        assert_eq!(
            (s.default_view, s.default_icon_size),
            (ViewMode::Icons, IconSize::MEDIUM)
        );
        assert_eq!(DefaultView::of(&s), DefaultView::Icons(IconSize::MEDIUM));
        // Columns leaves the size, so it is there again when icons are picked.
        DefaultView::Columns.store(&mut s);
        assert_eq!(s.default_icon_size, IconSize::MEDIUM);
        assert_eq!(DefaultView::of(&s), DefaultView::Columns);
    }

    /// A settings file from before the sizes were offered holds the view only: icons open at the
    /// size they always had.
    #[test]
    fn a_file_without_a_size_keeps_large_icons() {
        let old = serde_json::json!({
            "default_view": serde_json::to_value(ViewMode::Icons).expect("a view serializes"),
        });
        let s: Settings = serde_json::from_value(old).expect("an older file reads");
        assert_eq!(DefaultView::of(&s), DefaultView::Icons(IconSize::LARGE));
    }
}
