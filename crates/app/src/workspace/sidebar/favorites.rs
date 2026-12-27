// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Favorites section: its heading, the tiles' grid and the list under it with the
//! Recycle Bin, the places there that take dropped files, and renaming a favorite (#259).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, DragMoveEvent, Entity, FocusHandle,
    Focusable as _, MouseButton, MouseDownEvent, Pixels, SharedString, Subscription, Window, div,
    prelude::*, svg,
};
use rust_i18n::t;

use super::pin_drag::start_pin_drag;
use super::sections::{section_id, section_rule};
use super::tiles::tile_icon_size;
use super::tree::TreeIcon;
use super::{DraggedPin, FileDropTarget as _, Sidebar, SidebarAction, display_name, place_icon};
use crate::a11y::A11yExt as _;
use crate::assets::{Icon, folder_glyph};
use crate::explorer::drop_policy::{Role, Target as DropTarget};
use crate::explorer::enter::into_zip;
use crate::explorer::{Added, DropPlace, Edges, Look, TakesDrops as _};
use crate::settings::{PinSlot, SettingsStore, SidebarSection};
use crate::shell::Place;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::pindrop::{self, PinArea, PinDrops as _};
use crate::workspace::tabdrag::PlaceRow;
use crate::workspace::{DraggedTab, Workspace};

impl Sidebar {
    /// Pinned list row: draggable, flashes when just added. A folder or tab dragged over its top or
    /// bottom edge goes in above or below it (`workspace/pindrop.rs`). `file`: the favorite is a
    /// file (#348), which takes no files dropped into it, only folders joining the favorites
    /// beside it; a zip takes them as its icon in a list does (#1490). `ix` is its place among all
    /// the favorites listed, `slot` the one in its group, or among the ungrouped ones.
    fn pin_list_row(
        &self,
        ix: usize,
        slot: PinSlot,
        path: &Path,
        (label, file): (String, bool),
        row: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        let dragged = DraggedPin {
            path: path.to_path_buf(),
            label: label.into(),
            icon: if file {
                Icon::PageLine
            } else {
                folder_glyph(path)
            },
            from_tile: false,
            look: None,
        };
        let zip = file.then(|| into_zip(path)).flatten();
        let drops = if let Some(zip) = &zip {
            let zip = (zip.as_path(), Role::FavoriteZip);
            Workspace::favorite_drop_place(zip, false, ix, self.workspace.clone())
        } else if file {
            Workspace::favorites_gap_place(
                slot,
                &format!("fav-file-{ix}:{}", path.display()),
                self.workspace.clone(),
            )
        } else {
            let folder = (path, Role::Favorite);
            Workspace::favorite_drop_place(folder, false, ix, self.workspace.clone())
        };
        // Over this row, or over the "Pinned" heading (first in the list).
        let mark = match (self.pin_target.slot(), self.pin_target.mark()) {
            (Some(_), Some(m)) if m.area == PinArea::List && m.ix == ix => {
                Some(pindrop::insertion_mark(false, m.before))
            }
            (Some(PinSlot::List(0)), None) if slot == PinSlot::List(0) => {
                Some(pindrop::insertion_mark(false, true))
            }
            _ => None,
        };
        // The favorite being dragged, a list entry now: its row is the gap where it would land.
        let gap = self.favorite_drag.pin_dragging
            && cx.has_active_drag()
            && !self.favorite_drag.is_tile_now()
            && self.favorite_drag.dragged_pin() == Some(path);
        // Over a folded group, that takes it: the gap only keeps its room, so nothing moves away
        // from under the pointer.
        let lands =
            gap && (self.pin_target.slot()).is_none_or(|target| target.group() == slot.group());
        let row = div()
            .id(SharedString::from(format!("pin-row-{}", path.display())))
            .debug_selector(move || format!("pin-row-{ix}"))
            .relative()
            .rounded(theme::r_8())
            .when(gap, |d| {
                // A row's height with its border, so the rows under it don't move when it opens.
                d.h(theme::h_row_side())
                    .overflow_hidden()
                    .mx(theme::s_4())
            })
            .when(lands, |d| {
                // Where it lands, drawn like the block that showed the list takes it.
                d.debug_selector(|| "pin-row-gap".to_owned())
                    .border_1()
                    .border_dashed()
                    .border_color(theme::signal_line())
                    .bg(theme::signal_wash())
            })
            .child(if gap {
                div().invisible().child(row).into_any_element()
            } else {
                row
            })
            .children(mark)
            .with_file_drop(drops, cx)
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                    this.pin_hover(PinArea::List, ix, e, cx);
                }),
            )
            // A favorite dragged over the list (a tile taken out of the grid, or another entry)
            // takes this row's place at once, the rows making room: no insertion line.
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                    this.pin_over_row(ix, e, cx);
                }),
            )
            .with_pin_drops(&self.workspace)
            .on_drag(dragged, move |dragged, grab, _, cx| {
                start_pin_drag(&workspace, dragged, grab, cx)
            })
            .on_drop(self.on_window(move |this, dragged: &DraggedPin, window, cx| {
                this.drop_pin_in_list(dragged, slot, window, cx);
            }));
        match crate::workspace::pin_flash(path) {
            // Just pinned here: background fades out from the accent color.
            Some(serial) => row
                .with_animation(
                    ("pin-flash", serial as usize),
                    gpui::Animation::new(crate::motion::FLASH),
                    |el, t| el.bg(theme::blend(theme::signal_wash(), theme::clear(), t)),
                )
                .into_any_element(),
            None => row.into_any_element(),
        }
    }

    /// While a tile is dragged: a block under the Favorites heading, where it goes into the list.
    fn list_drop_block(&self, _cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("pin-list-drop")
            .debug_selector(|| "pin-list-drop".to_owned())
            // A row's height, as the gap it turns into: not squeezed by the list.
            .flex_none()
            .h(theme::h_row_side())
            .mx(theme::s_4())
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .border_1()
            .border_dashed()
            .border_color(theme::signal_line())
            .bg(theme::signal_wash())
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .child(t!("sidebar.drop_to_list").into_owned())
            .on_drag_move(self.on_window(|this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                this.pin_over_list(PinSlot::List(0), e, cx);
            }))
            .on_drop(self.on_window(|this, dragged: &DraggedPin, window, cx| {
                this.drop_pin_in_list(dragged, PinSlot::List(0), window, cx);
            }))
            .into_any_element()
    }

    /// A favorite taken from the list is dragged: the tiles show they take it.
    pub(super) fn list_invites_tiles(&self, cx: &App) -> bool {
        self.favorite_drag.pin_dragging
            && cx.has_active_drag()
            && self.favorite_drag.pin_from_list()
            && !self.favorite_drag.started_on_tile()
    }

    /// The places of the window's active pane, which the favorites are named and drawn from.
    pub(in crate::workspace) fn places<'a>(&self, cx: &'a App) -> &'a [Place] {
        self.props
            .view
            .as_ref()
            .map_or(&[][..], |view| &*view.read(cx).places)
    }

    /// The favorites shown as tiles: the user's list, or six common folders by default.
    pub(in crate::workspace) fn favorites(&self, cx: &App) -> Vec<(PathBuf, String, Icon)> {
        // Read only: the settings exist by the time the sidebar draws (memory-only in tests).
        let store = SettingsStore::try_global(cx);
        let default = crate::settings::Settings::default();
        let settings = store.as_ref().map_or(&default, |s| &s.read(cx).settings);
        tiles_of(settings, self.places(cx))
    }

    /// Pins section: the "Favorites" heading, then what it owns (#648): the draggable tiles, and
    /// the list below them: favorites whose name doesn't fit on a tile (#174), then the pinned
    /// folders. `rule`: it is right under the tabs, so a rule sets it apart; `offset`: where its
    /// rows start in the list they are drawn in.
    pub(super) fn render_pins(
        &self,
        current: Option<&Path>,
        rule: bool,
        offset: usize,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, Option<usize>) {
        let renaming = self.favorite_rename.is_some();
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let pinned = settings.pinned.clone();
        let groups = self.group_blocks(settings);
        let ungrouped = groups.first().map_or(pinned.len(), |g| g.rows.start);
        // Collapsed, Favorites keeps only its heading: the tiles go with the list (#648). While a
        // favorite is renamed it is drawn open, so the box shows (Rename from Home, #795).
        let collapsed = settings.is_collapsed(SidebarSection::Favorites) && !renaming;
        // Hidden (#323, #463): Favorites takes its tiles and its list with it; hiding Home only
        // removes the Home row. The Recycle Bin and the Shelf are sections of their own (#1026).
        let list_hidden = settings.is_hidden(SidebarSection::Favorites);
        let favorites = if list_hidden {
            Vec::new()
        } else {
            self.favorites(cx)
        };
        // A tile being dragged: the list shows it can go down there (a block under the tiles,
        // the heading shown for it even with nothing listed). Over the list it becomes a row, its
        // gap drawn like the block. A list entry dragged up onto the tiles shows nothing here:
        // the list only closes its gap.
        let tile_dragged = !list_hidden
            && self.favorite_drag.pin_dragging
            && cx.has_active_drag()
            && self.favorite_drag.is_tile_now()
            && self.favorite_drag.started_on_tile();
        // Nothing to head (no tile, no row, nothing dragged to the list): no heading, and no
        // placeholder text. "Add to favorites" makes it appear.
        let listed = !pinned.is_empty() || !groups.is_empty();
        let heading = !list_hidden && (!favorites.is_empty() || listed || tile_dragged);
        // Collapsed to its heading: the tiles and the list under it are not drawn.
        let folded = heading && collapsed;
        // The current folder is a favorite on show: its own row or tile is the selected one (#424).
        // In a group folded to its title it isn't.
        let at_favorite = !list_hidden
            && !folded
            && current.is_some_and(|here| {
                favorites.iter().any(|(p, ..)| p.as_path() == here)
                    || (pinned.iter().position(|p| p.as_path() == here))
                        .is_some_and(|ix| !groups.iter().any(|g| g.folded && g.rows.contains(&ix)))
            });
        self.fav_here.set(at_favorite);
        // Slots count every favorite, tiles or rows: drops and the saved order use them.
        let tile_count = favorites.len();
        let layout = self.tile_layout(tile_count);
        let mut tiles: Vec<AnyElement> = Vec::new();
        // Folded away, the tiles aren't drawn, nor their custom icons asked for.
        if !folded {
            let custom = self.favorite_icons(
                favorites.iter().map(|(path, ..)| path.as_path()),
                tile_icon_size(layout.large()),
                cx,
            );
            for (ix, ((path, label, icon), custom)) in favorites.into_iter().zip(custom).enumerate()
            {
                let here = current == Some(path.as_path());
                let cell = tiles.len();
                let tile = self.render_tile(ix, &path, label, (icon, custom), here, layout, cx);
                tiles.push(self.tile_drag_shell(ix, cell, &path, tile, cx));
            }
        }
        let mut out = Vec::new();
        if heading {
            if rule {
                out.push(section_rule(section_id(SidebarSection::Favorites).0));
            }
            out.push(
                self.section_header(SidebarSection::Favorites, collapsed, Vec::new(), cx)
                    // A folder or tab goes first in the list; with the list collapsed, or no
                    // folder pinned to show the spot above, the heading itself shows it (one
                    // mark, where it lands).
                    .when(
                        (collapsed || ungrouped == 0)
                            && self.pin_target.slot() == Some(PinSlot::List(0)),
                        |d| d.child(pindrop::insertion_mark(false, false)),
                    )
                    .on_drag_move(self.on_window(|this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                        this.pin_hover_at(PinSlot::List(0), e, cx);
                    }))
                    .drop_target(Workspace::favorites_gap_place(
                        PinSlot::List(0),
                        "fav-heading", self.workspace.clone()))
                    .on_drag_move(self.on_window(|this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                        this.pin_over_list(PinSlot::List(0), e, cx);
                    }))
                    .with_pin_drops(&self.workspace)
                    // Dropping on the heading puts it first in the list.
                    .on_drop(self.on_window(|this, dragged: &DraggedPin, window, cx| {
                        this.drop_pin_in_list(dragged, PinSlot::List(0), window, cx);
                    }))
                    .into_any_element(),
            );
        }
        // Collapsed to its heading: the tiles, the list and the Shelf under it go. The block
        // stays, under the heading, for a tile taken before it folded.
        if folded {
            // No grid to keep still or snap to; drawn again, it starts afresh.
            self.tile_rows.set(0);
            self.grid_height.set(None);
            if tile_dragged {
                out.push(self.list_drop_block(cx));
            }
            return (out, None);
        }
        // What the heading owns from here on: expanded, it drops in under it.
        let start = out.len();
        if list_hidden {
            // No grid to keep still or snap to; drawn again, it starts afresh.
            self.tile_rows.set(0);
            self.grid_height.set(None);
        } else {
            // Set before drawing the grid, which keeps the rows under it still by its index.
            self.tiles_item.set(offset + start);
            out.push(self.render_tile_grid(tiles, tile_count, layout, cx));
        }
        // Where a tile dropped into the list lands (first of the pinned folders), so the block
        // turns into its gap in place when it gets there.
        if tile_dragged {
            out.push(self.list_drop_block(cx));
        }
        if !list_hidden {
            // Each row stays its own item of the scrolling list, so one cut off at its bottom is
            // dimmed alone; a group is one item.
            out.extend(self.list_rows(&pinned[..ungrouped], 0, None, current, cx));
            let at = offset + out.len();
            out.extend(self.render_groups(groups, &pinned, current, at, cx));
        }
        (out, Some(start))
    }

    /// The rows of the favorites `paths`, which follow each other in the list from place `first`
    /// on, with the folders open under them. `title`: the title of the group they are in, whose
    /// rows they are for the keyboard and screen readers.
    pub(super) fn list_rows(
        &self,
        paths: &[PathBuf],
        first: usize,
        title: Option<&SharedString>,
        current: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if paths.is_empty() {
            return Vec::new();
        }
        // Named and drawn as on a tile: a drive is "Local Disk (C:)" with its icon, not "C:\"
        // with a folder's (#371). Named first, with the places and the names borrowed rather than
        // copied on every frame: drawing the rows needs `cx` to itself.
        let looks: Vec<(String, Option<Icon>, bool, PinSlot)> = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let places = self.places(cx);
            (first..)
                .zip(paths)
                .map(|(ix, path)| {
                    let label = favorite_label(settings, places, path);
                    let icon = places
                        .iter()
                        .find(|p| p.path == *path)
                        .map(|p| place_icon(p.kind));
                    let slot = settings.row_slot(ix, false);
                    (label, icon, settings.is_favorite_file(path), slot)
                })
                .collect()
        };
        // A folder's own icon (#274) on its row too, as on its tile (#1162), and a program's.
        let customs = self.favorite_icons(paths.iter().map(PathBuf::as_path), theme::icon(), cx);
        self.keys.nest.set(usize::from(title.is_some()));
        let mut rows = Vec::new();
        let mut keys: Vec<PlaceRow> = Vec::new();
        for (ix, ((path, (label, icon, file, slot)), custom)) in
            (first..).zip(paths.iter().zip(looks).zip(customs))
        {
            let row_at = rows.len();
            if file {
                // A file (#348): a row of its own, which opens it.
                rows.push(self.render_favorite_file(path, label.clone(), custom, title, cx));
            } else {
                self.render_tree(
                    path,
                    label.clone(),
                    None,
                    custom.map_or_else(|| icon.into(), TreeIcon::Custom),
                    0,
                    title,
                    current,
                    true,
                    &mut rows,
                    cx,
                );
            }
            // Shift+Alt with the arrows moves it in the list, as a drag does (#836).
            self.keys
                .set_pin(&super::tree::tree_key(true, 0, path), path, slot);
            // The list row itself (not its expanded children) is draggable: reorder or drop onto tiles.
            let row = rows.remove(row_at);
            rows.insert(
                row_at,
                self.pin_list_row(ix, slot, path, (label, file), row, cx),
            );
            keys.extend((0..rows.len() - row_at).map(|n| PlaceRow::Pinned(path.clone(), n)));
        }
        self.keys.nest.set(0);
        // A parent for each row, so a folder pinned and also shown under This PC doesn't repeat an
        // element id (the screen reader tree needs them unique).
        rows.into_iter()
            .zip(keys)
            .enumerate()
            .map(|(ix, (row, key))| {
                self.favorite_drag.rows.item(
                    key,
                    div()
                        .id(("pinned", ix))
                        .flex()
                        .flex_col()
                        .child(row)
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// Physical size a favorite's custom icon, drawn `size` wide, is asked for at: by the
    /// window's scale, not the active view's, which a Home or Settings page leaves at 1 and so
    /// had the icons asked for too small and stretched (#761).
    pub(crate) fn favorite_icon_px(&self, size: Pixels) -> u32 {
        crate::media::icon_source_px(f32::from(size), self.window_scale.get())
    }

    /// The icons of the favorites at `paths` that have one of their own (the one the user chose,
    /// #1205; a folder's custom one, #274; a program's or a shortcut's, #1444), drawn `size` wide:
    /// asked of the media cache each frame the tiles draw (so it keeps them), and `None` for the
    /// rest, which keep their place's or type's icon. Only on local disks, where the list asks for
    /// them too. The collapsed sidebar's column (#808) and the favorites' list (#1162) ask for them
    /// too.
    pub(in crate::workspace) fn favorite_icons<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path>,
        size: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<gpui::RenderImage>>> {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let items: Vec<_> = paths
            .into_iter()
            .map(|path| settings.favorite_look(path))
            .collect();
        self.own_icons(self.workspace.entity_id(), &items, size, cx)
    }

    /// The custom icons of the folders at `paths`, asked for by `owner`: what it asks for in a
    /// frame replaces only what it asked for before, so the tabs (#1176) and the favorites keep
    /// each other's icons.
    pub(in crate::workspace) fn folder_icons<'a>(
        &self,
        owner: gpui::EntityId,
        paths: impl IntoIterator<Item = &'a Path>,
        size: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<gpui::RenderImage>>> {
        let items: Vec<_> = paths
            .into_iter()
            .map(|path| crate::media::Favorite {
                path,
                file: false,
                chose: None,
            })
            .collect();
        self.own_icons(owner, &items, size, cx)
    }

    /// The icons of their own that `items` have.
    fn own_icons(
        &self,
        owner: gpui::EntityId,
        items: &[crate::media::Favorite],
        size: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<gpui::RenderImage>>> {
        let Some(view) = self.props.view.clone() else {
            return vec![None; items.len()];
        };
        let media = view.read(cx).media.clone();
        let px = self.favorite_icon_px(size);
        media.update(cx, |m, cx| m.own_icons(owner, items, px, cx))
    }

    /// The Recycle Bin, a section of its own (#1026): its row, which takes files dropped on it
    /// (recycled; Shift: deleted).
    /// `indent`: it stands under the favorites' list, so its icon lines up with theirs.
    pub(super) fn render_recycle_section(
        &self,
        indent: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("recycle-drop")
            .debug_selector(|| "recycle-drop".to_owned())
            .relative()
            .child(self.render_recycle_row(indent, cx))
            .with_file_drop(Workspace::recycle_drop_place(&self.workspace), cx)
            .into_any_element()
    }

    /// The Recycle Bin's row. Click opens it here (Ctrl: new tab; middle click: a new tab
    /// behind). Its menu has its own commands, then the section's: hide it, move it among the
    /// sections (#1026).
    fn render_recycle_row(&self, indent: bool, cx: &mut Context<Self>) -> AnyElement {
        let open = self.props.recycle_open;
        let menu = recycle_menu(cx);
        let bin_icon = crate::recycle_bin::bin_icon(cx);
        let row_menu = menu.clone();
        let row = div()
            .id("open-recycle")
            .debug_selector(|| "open-recycle".to_owned())
            .a11y(gpui::Role::TreeItem, t!("recycle.title"))
            .aria_selected(open)
            // Where the layout editor finds the section (`layout/marks.rs`).
            .map(|d| {
                crate::layout::marks::mark(
                    d,
                    crate::layout::marks::Mark::Item(crate::layout::Item::RecycleBin),
                )
            })
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            // Standing alone, its icon is where Home's and the headings' are (the row's 8 px);
            // under the favorites' list it makes room for the tree's chevron instead (#1028).
            .pl(if indent { theme::s_4() } else { theme::s_8() })
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            // Shown in the active tab: marked like the current folder in the tree above.
            .relative()
            .when(open, |d| d.bg(theme::selection()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            // Same width as a tree chevron, so the icon lines up with the folders above.
            .when(indent, |d| d.child(div().size(theme::s_20()).flex_none()))
            .child(
                div()
                    .debug_selector(move || format!("sidebar-bin {bin_icon:?}"))
                    .flex_none()
                    .child(
                        svg()
                            .debug_selector(|| "recycle-icon".to_owned())
                            .path(bin_icon.path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text_muted()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(theme::s_4())
                    .child(t!("recycle.title").into_owned()),
            )
            .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                let kind = super::super::pages::PageKind::Recycle;
                if !this.ctrl_clicked_page(kind, e.modifiers(), window, cx) {
                    this.open_recycle(false, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(|this, e: &MouseDownEvent, window, cx| {
                    this.open_page_in_background(super::super::pages::PageKind::Recycle, e.modifiers.control, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            );
        self.nav_row(
            row,
            gpui::SharedString::from("recycle"),
            open,
            move || super::super::sidebar_keys::NavRow {
                depth: 0,
                expanded: None,
                open: std::rc::Rc::new(|this, window, cx| this.open_recycle(false, window, cx)),
                expand: None,
                menu: Some(std::rc::Rc::new(move |_, _| row_menu.clone())),
                pin: None,
                // A section of its own: Shift+Alt with the arrows moves it among the others.
                section: Some(crate::layout::Item::RecycleBin),
            },
            self.workspace.clone(),
        )
        .into_any_element()
    }

    /// The box to draw for `path` while it is the favorite being renamed.
    pub(crate) fn favorite_rename_box(&self, path: &Path) -> Option<Entity<TextInput>> {
        self.favorite_rename
            .as_ref()
            .filter(|r| matches!(&r.what, Renamed::Favorite { path: p, .. } if p == path))
            .map(|r| r.input.clone())
    }

    /// The same for the group called `name`.
    pub(crate) fn group_rename_box(&self, name: &str) -> Option<Entity<TextInput>> {
        self.favorite_rename
            .as_ref()
            .filter(|r| matches!(&r.what, Renamed::Group(n) if n == name))
            .map(|r| r.input.clone())
    }

    /// Whether the box to rename the group called `name` in is drawn for the first time.
    pub(super) fn group_rename_starts(&self, name: &str) -> bool {
        self.favorite_rename
            .as_ref()
            .filter(|r| matches!(&r.what, Renamed::Group(n) if n == name))
            .is_some_and(|r| !r.drawn.replace(true))
    }

    /// Whether the favorite being renamed is one of `items`.
    pub(super) fn renames_one_of(&self, items: &[PathBuf]) -> bool {
        self.favorite_rename.as_ref().is_some_and(
            |r| matches!(&r.what, Renamed::Favorite { path, .. } if items.contains(path)),
        )
    }
}

/// The menu of the Recycle Bin's row, and of its button in the collapsed sidebar (#2018).
pub(in crate::workspace) fn recycle_menu(cx: &App) -> Vec<(gpui::SharedString, SidebarAction)> {
    let mut menu = vec![
        (
            t!("sidebar.open_in_new_tab").to_string().into(),
            SidebarAction::OpenRecycleInNewTab,
        ),
        // Asked first, exactly as the page's own buttons do (#679).
        (
            t!("recycle.restore_all").to_string().into(),
            SidebarAction::RestoreAllRecycled,
        ),
        (
            t!("recycle.empty_bin").to_string().into(),
            SidebarAction::EmptyRecycleBin,
        ),
    ];
    menu.extend(super::sections::section_menu(
        SidebarSection::RecycleBin,
        cx,
    ));
    menu
}

/// What the favorite at `path` is called: the name the user gave it (#259), else its default.
pub(in crate::workspace) fn favorite_label(
    settings: &crate::settings::Settings,
    places: &[Place],
    path: &Path,
) -> String {
    settings
        .favorite_name(path)
        .map_or_else(|| favorite_default(settings, places, path), str::to_owned)
}

/// What a favorite is called without a name of its own: the place's name (a mapped drive's custom
/// one included), or the folder's or file's. A shortcut goes without its extension, as in the list.
fn favorite_default(settings: &crate::settings::Settings, places: &[Place], path: &Path) -> String {
    if let Some(place) = places.iter().find(|p| p.path == path) {
        return crate::place_names::place_label(&settings.place_names, place);
    }
    let name = display_name(path);
    if settings.is_favorite_file(path) {
        arke_core::filetype::without_shortcut_extension(&name).to_owned()
    } else {
        name
    }
}

/// What is renamed in place in the favorites.
enum Renamed {
    Favorite {
        path: PathBuf,
        /// Its name without one of its own; typing it (or nothing) brings it back.
        default: String,
    },
    /// A group of them (#1272), by the name it has; typing nothing keeps it.
    Group(String),
}

/// A favorite or a group being renamed in place, and the box it is typed in.
pub(in crate::workspace) struct FavoriteRename {
    what: Renamed,
    input: Entity<TextInput>,
    /// The box has been drawn (kept for a group's).
    drawn: std::cell::Cell<bool>,
    /// Started with F2 in the sidebar: the keyboard goes back there after (`rename_returns_to`).
    /// Otherwise to the folder or page shown.
    back: Option<FocusHandle>,
    _subscriptions: [Subscription; 2],
}

/// Home's favorite cards (#173) with their names and icons, in order: the same as the sidebar's
/// tiles, also while the sidebar shows them as a list.
pub(in crate::workspace) fn home_favorites(
    places: &[Place],
    cx: &mut App,
) -> Vec<(PathBuf, String, Icon)> {
    let store = SettingsStore::global(cx);
    let settings = &store.read(cx).settings;
    named(settings, places, settings.home_favorites(places))
}

/// The sidebar's tiles with their names and icons, in order.
fn tiles_of(
    settings: &crate::settings::Settings,
    places: &[Place],
) -> Vec<(PathBuf, String, Icon)> {
    named(settings, places, settings.tiles(places))
}

/// The favorites `paths` with the names and icons they show.
fn named(
    settings: &crate::settings::Settings,
    places: &[Place],
    paths: Vec<PathBuf>,
) -> Vec<(PathBuf, String, Icon)> {
    paths
        .into_iter()
        .map(|path| {
            let label = favorite_label(settings, places, &path);
            let icon = match places.iter().find(|p| p.path == path) {
                Some(p) => place_icon(p.kind),
                // Neither a known folder nor a listed drive: drive roots (e.g. an unplugged USB
                // stick) get the drive icon, the rest a folder.
                None if path.parent().is_none() => Icon::Drive,
                None => folder_glyph(&path),
            };
            (path, label, icon)
        })
        .collect()
}

impl Workspace {
    /// The favorite that shows the folder `path` as `role`, item `ix` of the tiles (`tile`) or of
    /// the list, as a place that takes file drags: into its folder, or, at its thin edges, the
    /// dragged folders join the favorites beside it.
    pub(super) fn favorite_drop_place(
        (path, role): (&Path, Role),
        tile: bool,
        ix: usize,
        ws: gpui::WeakEntity<Self>,
    ) -> DropPlace {
        let (list, edges, area) = if tile {
            (pindrop::TILES, Edges::LeftRight, PinArea::Tiles)
        } else {
            (pindrop::LIST, Edges::TopBottom, PinArea::List)
        };
        let side = if tile { "tile" } else { "row" };
        DropPlace::folder(path, role, Self::tab_target(&ws))
            .edges(edges)
            .item(list, ix)
            .key(format!("fav-{side}-{ix}:{}", path.display()))
            .on_add(move |added, _, cx| {
                if let Added::Favorites { items, at } = added {
                    let _ = ws.update(cx, |ws, cx| {
                        let settings = &SettingsStore::global(cx).read(cx).settings;
                        let slot = pindrop::slot_at(area, ix, at, settings);
                        ws.pin_paths(&items, slot, cx);
                    });
                }
            })
    }

    /// A place where dragged folders join the favorites at `slot` and nothing else is dropped
    /// (the Favorites heading, a group, the "Add to favorites" slot, the tiles' gaps).
    pub(super) fn favorites_gap_place(
        slot: PinSlot,
        key: &str,
        ws: gpui::WeakEntity<Self>,
    ) -> DropPlace {
        let (list, ix) = pindrop::place_item(slot);
        DropPlace::new(DropTarget::FavoritesGap, Self::tab_target(&ws))
            .key(key.to_owned())
            .item(list, ix)
            .look(Look::Not)
            .on_add(move |added, _, cx| {
                if let Added::Favorites { items, .. } = added {
                    let _ = ws.update(cx, |ws, cx| ws.pin_paths(&items, slot, cx));
                }
            })
    }

    /// The Recycle Bin row as a place that takes file drags: they are recycled (Shift: deleted).
    /// A section of its own since 0.13 (#1026), it no longer adds folders to the favorites.
    pub(super) fn recycle_drop_place(ws: &gpui::WeakEntity<Self>) -> DropPlace {
        DropPlace::new(DropTarget::RecycleBin, Self::tab_target(ws)).key("recycle-row")
    }

    /// Favorite tiles: the user's list, or six common folders by default.
    pub(in crate::workspace) fn favorites(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<(PathBuf, String, Icon)> {
        // The places borrowed, not copied: the sidebar asks for these on every frame.
        let store = SettingsStore::global(cx);
        tiles_of(
            &store.read(cx).settings,
            &self.active_view().read(cx).places,
        )
    }

    /// The favorites drawn as tiles, in order: the grid the tiles reorder and slide on.
    pub(in crate::workspace) fn tile_favorites(&self, cx: &mut Context<Self>) -> Vec<PathBuf> {
        self.favorites(cx)
            .into_iter()
            .map(|(path, ..)| path)
            .collect()
    }

    // --- Renaming favorites (#259) ---

    /// Starts renaming a favorite in its tile or row. The name is Arke's own and shows only for
    /// the favorite; the folder keeps its name everywhere else.
    pub(super) fn start_favorite_rename(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let places = Arc::clone(&self.active_view().read(cx).places);
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let listed = |paths: &[PathBuf]| paths.iter().any(|p| p == path);
        if !listed(&settings.tiles(&places)) && !listed(&settings.pinned) {
            return;
        }
        let default = favorite_default(settings, &places, path);
        let text = settings
            .favorite_name(path)
            .map_or_else(|| default.clone(), str::to_owned);
        let path = path.to_path_buf();
        self.start_rename(Renamed::Favorite { path, default }, text, window, cx);
    }

    /// Starts renaming the group called `name` (#1272) in its title.
    pub(super) fn start_group_rename(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        if let Some(ix) = settings.group_named(name) {
            let name = settings.favorite_groups[ix].name.clone();
            self.start_rename(Renamed::Group(name.clone()), name, window, cx);
        }
    }

    /// Opens the box that `what`, now called `text`, is renamed in.
    fn start_rename(
        &mut self,
        what: Renamed,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The box is drawn in the full sidebar, so it has to show: collapsed, it opens over the
        // content for the rename (Rename in Home's menu, #795).
        let peek = self.sidebar_is_rail() && !self.sidebar.read(cx).peek.is_open();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text(text, cx);
            input.select_all_text(cx);
            input
        });
        let focus = input.read(cx).focus_handle(cx);
        let subscriptions =
            [
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Confirm => this.commit_favorite_rename(window, cx),
                        InputEvent::Cancel => this.cancel_favorite_rename(window, cx),
                        InputEvent::Changed => {}
                    }
                }),
                // Clicking elsewhere keeps what was typed, like renaming a file.
                cx.on_blur(&focus, window, |this, window, cx| {
                    this.commit_favorite_rename(window, cx);
                }),
            ];
        self.sidebar.update(cx, |s, _| {
            s.favorite_rename = Some(FavoriteRename {
                what,
                input,
                drawn: std::cell::Cell::new(false),
                back: None,
                _subscriptions: subscriptions,
            });
        });
        if peek {
            self.rename_peek(cx);
        }
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_favorite_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.sidebar.update(cx, |s, _| s.favorite_rename.take()) else {
            return;
        };
        self.end_rename_peek(cx);
        let typed = rename.input.read(cx).committed_text();
        match &rename.what {
            Renamed::Favorite { path, default } => {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.rename_favorite(path, &typed, default), cx);
                });
            }
            Renamed::Group(name) => self.rename_group(name, &typed, cx),
        }
        self.focus_back(rename.back.as_ref(), window, cx);
        cx.notify();
    }

    fn cancel_favorite_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(rename) = self.sidebar.update(cx, |s, _| s.favorite_rename.take()) {
            self.end_rename_peek(cx);
            self.focus_back(rename.back.as_ref(), window, cx);
            cx.notify();
        }
    }

    /// The favorite being renamed gives the keyboard back to `back` once done (F2 in the sidebar).
    pub(in crate::workspace) fn rename_returns_to(&self, back: FocusHandle, cx: &mut App) {
        self.sidebar.update(cx, |s, _| {
            if let Some(rename) = s.favorite_rename.as_mut() {
                rename.back = Some(back);
            }
        });
    }

    /// After a rename: the keyboard goes back to the sidebar when F2 there started it, otherwise
    /// to the folder or page shown.
    fn focus_back(
        &mut self,
        back: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match back {
            Some(back) => window.focus(back, cx),
            None => self.focus_active(window, cx),
        }
    }
}
