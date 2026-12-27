// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arranging the window's regions in place (`layout.rs` has the model): the rows the regions'
//! right-click menus get, what they do, and the notices and words screen readers are told.
//!
//! Each arrangeable item's menu starts with what can be done to it here, and only that: "Move
//! left" or "Move right" (up or down in the sidebar) where it has a place to go, "Hide" where it
//! can be hidden (#836, R-2: Shift+Alt with the arrows does the same from the keyboard). Every
//! menu of a region then has "Show hidden items ›" while something is hidden there, a submenu
//! listing them, and "Reset …" while the region isn't as built, which resets at
//! once and offers Undo on the notice (R-12). The pane bar's menus end with "Edit layout…", as
//! the navigation group's pen does ([`crate::layout::EditLayout`]): the layout editor
//! (`edit_layout.rs`). Back's and Forward's history menus end with where else the navigation
//! group can go (R-6).

use std::rc::Rc;

use gpui::{App, Context, SharedString, Window};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{SidebarAction, SidebarRow};
use crate::key_reorder::KeyMove;
use crate::layout::{self, Area, EditLayout, Item, Region};
use crate::settings::{NavPlace, SettingsStore};

/// What a row of a region's menu does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LayoutAction {
    /// Moves `item` one place `to` among `shown`, the items of its region drawn when the menu
    /// opened.
    Move {
        item: Item,
        to: KeyMove,
        shown: Vec<Item>,
    },
    Hide(Item),
    /// A row of "Show hidden items": puts it back.
    Show(Item),
    /// A row of the sidebar's "Show hidden items" for a place taken off it on its own (a drive,
    /// a folder of This PC, #670): puts it back.
    ShowPlace(std::path::PathBuf),
    /// "Show hidden items ›": a submenu of the area's hidden items.
    Hidden(Area),
    /// "Add back default folders ›" in the Favorites heading's menu (#1081): a submenu of the
    /// default folders that aren't favorites now; picking one adds it back.
    DefaultFolders,
    /// "Reset …": the area as built, with Undo on the notice.
    Reset(Area),
    /// A button of the navigation group goes there.
    NavTo(Item, NavPlace),
    /// The Shelf or the Recycle Bin goes to the sidebar's bottom row (`true`), or among the
    /// sections above it.
    ToFoot(Item, bool),
    /// "Edit layout…".
    Edit,
}

impl LayoutAction {
    /// The icon on the left of its row.
    pub(super) const fn glyph(&self) -> Option<crate::assets::Icon> {
        use crate::assets::Icon;
        Some(match self {
            Self::Hide(_) => Icon::EyeOff,
            Self::Reset(_) => Icon::Undo,
            Self::NavTo(_, NavPlace::SidebarTop) => Icon::Sidebar,
            Self::NavTo(..) | Self::ToFoot(..) => Icon::ArrowRight,
            Self::Edit => Icon::Rename,
            Self::DefaultFolders => Icon::Plus,
            Self::Move { .. } | Self::Show(_) | Self::ShowPlace(_) | Self::Hidden(_) => {
                return None;
            }
        })
    }

    /// Which group of the menu it is in: a line parts the groups (`sidebar/menu.rs`).
    pub(super) const fn group(&self) -> u8 {
        match self {
            Self::Move { .. } | Self::Hide(_) | Self::DefaultFolders | Self::ToFoot(..) => 0,
            Self::NavTo(..) => 1,
            Self::Hidden(_) | Self::Reset(_) => 2,
            Self::Edit => 3,
            Self::Show(_) | Self::ShowPlace(_) => 4,
        }
    }

    /// The keys that do the same, shown on the right of its row.
    pub(super) fn shortcut(&self) -> Option<SharedString> {
        let Self::Move { item, to, .. } = self else {
            return None;
        };
        let across = item.region().across();
        Some(SharedString::from(match (to, across) {
            (KeyMove::Earlier | KeyMove::Above, true) => "Shift+Alt+←",
            (KeyMove::Later | KeyMove::Below, true) => "Shift+Alt+→",
            (KeyMove::Earlier | KeyMove::Above, false) => "Shift+Alt+↑",
            (KeyMove::Later | KeyMove::Below, false) => "Shift+Alt+↓",
            (KeyMove::First, _) => "Shift+Alt+Home",
            (KeyMove::Last, _) => "Shift+Alt+End",
        }))
    }

    /// Its row opens a submenu (`sidebar/submenu.rs`).
    pub(super) const fn opens_list(&self) -> bool {
        matches!(self, Self::Hidden(_) | Self::DefaultFolders)
    }
}

fn row(label: impl Into<SharedString>, action: LayoutAction) -> SidebarRow {
    (label.into(), SidebarAction::Layout(action))
}

/// The rows of `item`'s own menu: where it can move among `shown` (the items of its region drawn
/// now) and Hide where it can be hidden. The sidebar's sections list Hide first, as their menu
/// did before; the pane bar's buttons their moves (left, then right).
pub(super) fn item_rows(item: Item, shown: &[Item]) -> Vec<SidebarRow> {
    let hide = item.hideable().then(|| {
        row(
            t!("layout.hide_item", name = item.name()),
            LayoutAction::Hide(item),
        )
    });
    let mut moves = Vec::new();
    if item.orderable()
        && let Some(at) = shown.iter().position(|i| *i == item)
    {
        let across = item.region().across();
        let step = |to: KeyMove| LayoutAction::Move {
            item,
            to,
            shown: shown.to_vec(),
        };
        if at > 0 {
            let label = if across {
                t!("layout.move_left")
            } else {
                t!("layout.move_up")
            };
            moves.push(row(label, step(KeyMove::Earlier)));
        }
        if at + 1 < shown.len() {
            let label = if across {
                t!("layout.move_right")
            } else {
                t!("layout.move_down")
            };
            moves.push(row(label, step(KeyMove::Later)));
        }
    }
    if item.region() == Region::Sidebar {
        hide.into_iter().chain(moves).collect()
    } else {
        moves.into_iter().chain(hide).collect()
    }
}

/// The rows every menu of `area` has: "Show hidden items ›" while something is hidden there, and
/// "Reset …" while it isn't as built.
pub(super) fn area_rows(area: Area, cx: &App) -> Vec<SidebarRow> {
    let Some(store) = SettingsStore::try_global(cx) else {
        return Vec::new();
    };
    let s = &store.read(cx).settings;
    let mut rows = Vec::new();
    // The sidebar's list has the places taken off one by one too (#670).
    let places = area == Area::Sidebar && !s.hidden_places.is_empty();
    if places || !layout::hidden_items(area, s).is_empty() {
        rows.push(row(t!("layout.show_hidden"), LayoutAction::Hidden(area)));
    }
    if !layout::is_builtin(area, s) {
        rows.push(row(area.reset_label(), LayoutAction::Reset(area)));
    }
    rows
}

/// "Move to pane bar" or "Move to sidebar" for `item` of the navigation group: the place it
/// isn't in.
pub(super) fn nav_rows(item: Item, cx: &App) -> Vec<SidebarRow> {
    let now = nav_place_of(item, cx);
    [
        (NavPlace::PaneBar, t!("layout.to_pane_bar")),
        (NavPlace::SidebarTop, t!("layout.to_sidebar")),
    ]
    .into_iter()
    .filter(|(place, _)| *place != now)
    .map(|(place, label)| row(label, LayoutAction::NavTo(item, place)))
    .collect()
}

/// Where `item` of the navigation group is now.
fn nav_place_of(item: Item, cx: &App) -> NavPlace {
    SettingsStore::try_global(cx).map_or_else(NavPlace::default, |s| {
        layout::nav_item_place(item, &s.read(cx).settings)
    })
}

/// The navigation group's buttons drawn where `item` is, in their order: what it moves among.
fn nav_shown(item: Item, cx: &App) -> Vec<Item> {
    SettingsStore::try_global(cx).map_or_else(Vec::new, |s| {
        let s = &s.read(cx).settings;
        layout::nav_at(layout::nav_item_place(item, s), s)
    })
}

/// "Edit layout…".
pub(super) fn edit_row() -> SidebarRow {
    row(t!("layout.edit_menu"), LayoutAction::Edit)
}

/// The menu of the pane bar (`item`: of one of its buttons, among `shown`; `None`: of the bar
/// itself, its fixed buttons and the room between them).
pub(super) fn pane_bar_menu(item: Option<Item>, shown: &[Item], cx: &App) -> Vec<SidebarRow> {
    match item {
        // Refresh and the pen, in the pane bar: the navigation group's menu.
        Some(item) if item.region() == Region::Nav => nav_item_menu(item, cx),
        _ => {
            let mut rows = item.map_or_else(Vec::new, |item| item_rows(item, shown));
            rows.extend(area_rows(Area::PaneBar, cx));
            rows.push(edit_row());
            rows
        }
    }
}

/// The menu of Refresh or the pen, wherever it is: where else it can go, moving it among the
/// buttons beside it, Hide, and the group's own rows.
pub(super) fn nav_item_menu(item: Item, cx: &App) -> Vec<SidebarRow> {
    let mut rows = nav_rows(item, cx);
    rows.extend(item_rows(item, &nav_shown(item, cx)));
    rows.extend(area_rows(Area::Nav, cx));
    rows.push(edit_row());
    rows
}

/// The sidebar's sections drawn now, in their order: those shown, and the tabs while they are in
/// the sidebar.
pub(super) fn sidebar_shown(cx: &App) -> Vec<Item> {
    let Some(store) = SettingsStore::try_global(cx) else {
        return Vec::new();
    };
    let vertical = !Workspace::horizontal_tabs(cx);
    let s = &store.read(cx).settings;
    layout::sections(s)
        .into_iter()
        .filter(|item| !layout::is_hidden(*item, s) && (*item != Item::Tabs || vertical))
        .collect()
}

/// The row that takes `item` to the sidebar's bottom row, or from there back into the list; `None`
/// for one the bottom row has no room for.
pub(super) fn foot_row(item: Item, cx: &App) -> Option<SidebarRow> {
    if !layout::fits_foot(item) {
        return None;
    }
    let in_foot = layout::foot(&SettingsStore::try_global(cx)?.read(cx).settings).contains(&item);
    let label = if in_foot {
        t!("layout.to_list")
    } else {
        t!("layout.to_foot")
    };
    Some(row(label, LayoutAction::ToFoot(item, !in_foot)))
}

impl Workspace {
    /// The pen, "Edit layout…" or the command palette's entry: the layout editor opens
    /// (`edit_layout.rs`).
    pub(super) fn edit_layout(
        &mut self,
        _: &EditLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_layout_editor(window, cx);
    }

    /// A row of a region's menu.
    pub(super) fn run_layout_action(
        &mut self,
        action: LayoutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            LayoutAction::Move { item, to, shown } => {
                let mut moved = None;
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| moved = layout::move_among(st, item, &shown, to), cx);
                });
                if let Some((place, count)) = moved {
                    self.tell(item, layout::moved_text(item, place, count), cx);
                }
            }
            LayoutAction::Hide(item) | LayoutAction::Show(item) => {
                let hide = matches!(action, LayoutAction::Hide(_));
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| layout::set_hidden(st, item, hide), cx);
                });
                self.tell(item, layout::hidden_text(item, hide), cx);
                // Off the sidebar the Recycle Bin is still a click away, on Home among the
                // drives (#31).
                if hide && item == Item::RecycleBin {
                    self.active_view().update(cx, |e, cx| {
                        e.notice.text = Some(t!("sidebar.recycle_on_home").into_owned());
                        cx.notify();
                    });
                }
            }
            LayoutAction::ToFoot(item, to_foot) => {
                let mut moved = false;
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| moved = layout::move_foot(st, item, to_foot), cx);
                });
                if moved {
                    self.tell(item, layout::foot_text(item, to_foot), cx);
                }
            }
            LayoutAction::ShowPlace(path) => {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.set_place_hidden(&path, false), cx);
                });
            }
            LayoutAction::Reset(area) => self.reset_area(area, cx),
            LayoutAction::NavTo(item, place) => {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| _ = layout::move_nav(st, item, place, None), cx);
                });
            }
            LayoutAction::Edit => self.edit_layout(&EditLayout, window, cx),
            // Their rows open a submenu (`sidebar/submenu.rs`).
            LayoutAction::Hidden(_) | LayoutAction::DefaultFolders => {}
        }
        cx.notify();
    }

    /// Resets `area` at once; the notice says so and offers Undo, which puts it back as it was
    /// (R-12), as for a favorite dragged off the sidebar.
    fn reset_area(&mut self, area: Area, cx: &mut Context<Self>) {
        let mut saved = None;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| saved = Some(layout::reset(st, area)), cx);
        });
        let Some(saved) = saved else {
            return;
        };
        let text = area.reset_done().into_owned();
        self.active_view().update(cx, |view, cx| {
            view.notice.text = Some(text.clone());
            view.notice.actions = vec![crate::explorer::NoticeAction {
                text: text.clone(),
                label: t!("toast.undo").into_owned().into(),
                run: Rc::new(move |cx: &mut App| {
                    SettingsStore::global(cx).update(cx, |s, cx| {
                        s.update(|st| saved.restore(st), cx);
                    });
                }),
            }];
            cx.notify();
        });
        // Screen readers hear it from the sidebar or the pane bar, whichever was reset.
        let item = match area {
            Area::Sidebar => Item::Home,
            Area::PaneBar | Area::Nav => Item::Sort,
        };
        self.tell(item, text, cx);
    }

    /// Tells screen readers `text` about `item`, from the region it is in: the sidebar's sections
    /// from the sidebar, the rest from the active pane's bar.
    pub(super) fn tell(&self, item: Item, text: String, cx: &mut Context<Self>) {
        if item.region() == Region::Sidebar {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.keys.tell(text);
                cx.notify();
            });
        } else {
            self.active_view()
                .update(cx, |view, cx| view.tell_bar(text, cx));
        }
    }

    /// Opens the pane bar's menu at `position`, for `item` among `shown` (or the bar itself).
    pub(super) fn open_pane_bar_menu(
        &mut self,
        item: Option<Item>,
        shown: &[Item],
        position: gpui::Point<gpui::Pixels>,
        by_key: bool,
        cx: &mut Context<Self>,
    ) {
        let items = pane_bar_menu(item, shown, cx);
        self.open_sidebar_menu(position, items, cx);
        if by_key {
            self.show_menu_cues();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(rows: &[SidebarRow]) -> Vec<String> {
        rows.iter().map(|(label, _)| label.to_string()).collect()
    }

    /// An item's menu offers only the moves it can make and Hide only where it can be hidden.
    #[test]
    fn an_items_menu_has_only_what_it_can_do() {
        let shown = [Item::Open, Item::Cut, Item::Copy];
        let first = item_rows(Item::Open, &shown);
        assert_eq!(
            labels(&first),
            [
                t!("layout.move_right").into_owned(),
                t!("layout.hide_item", name = t!("sel.open")).into_owned()
            ]
        );
        let middle = item_rows(Item::Cut, &shown);
        assert_eq!(middle.len(), 3);
        // The sections list Hide first, and move up and down; the tabs can't be hidden.
        let sections = [Item::Home, Item::Tabs, Item::ThisPc];
        assert_eq!(
            labels(&item_rows(Item::Tabs, &sections)),
            [
                t!("layout.move_up").into_owned(),
                t!("layout.move_down").into_owned()
            ]
        );
        assert_eq!(
            labels(&item_rows(Item::ThisPc, &sections)),
            [
                t!("layout.hide_item", name = t!("sidebar.this_pc")).into_owned(),
                t!("layout.move_up").into_owned()
            ]
        );
        // Back moves among the buttons beside it, and can be hidden (#948).
        assert_eq!(
            labels(&item_rows(Item::Back, &[Item::Back, Item::Forward])),
            [
                t!("layout.move_right").into_owned(),
                t!("layout.hide_item", name = t!("layout.back")).into_owned()
            ]
        );
        let Some((_, SidebarAction::Layout(step))) = middle.first() else {
            panic!("a move first: {middle:?}");
        };
        assert_eq!(step.shortcut().as_deref(), Some("Shift+Alt+←"));
    }
}
