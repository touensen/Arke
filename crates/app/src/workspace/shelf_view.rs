// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The shelf in the sidebar (`shelf.rs` holds the items).
//!
//! - Its items show in a card ([`card`]) that stays open while the folders change: above the
//!   sidebar's bottom row ([`Sidebar::render_shelf_panel`]), and under the Shelf's row in the
//!   sidebar's list ([`Sidebar::render_shelf`]).
//! - The row takes files dropped on it (from Arke or Windows), a click shows or hides the card,
//!   and its menu has "Copy here", "Move here", "Clear shelf" and "Hide" (#323).
//! - "Copy here" / "Move here" act on the active tab's folder, with the items selected on the card
//!   or, when none is, with all of them.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use gpui::{
    AnimationExt, AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, SharedString,
    Stateful, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{Sidebar, SidebarAction, section_menu};
use super::sidebar_keys::NavRow;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{DragPreview, DraggedFiles, ShelfDrag, TakesDrops as _};
use crate::settings::SidebarSection;
use crate::shelf::{ShelfItem, ShelfStore};
use crate::theme;

mod card;

pub(super) use card::{ShelfPanel, is_item};

/// The Shelf row's key among the sidebar's rows (`sidebar_keys.rs`).
pub(super) const SHELF_ROW: &str = "shelf";

/// The empty shelf's tooltip: what it is for, and the key that adds the selection to it when it
/// has one (it can be changed or cleared in Settings).
pub(super) fn shelf_tip(cx: &gpui::App) -> String {
    let gap = t!("fail.sentence_gap");
    let tip = t!("shelf.tip");
    match crate::commands::key_now("add_to_shelf", cx) {
        Some(shortcut) => format!("{tip}{gap}{}", t!("shelf.tip_key", shortcut = shortcut)),
        None => format!("{tip}{}", gap.trim_end()),
    }
}

/// Icon kind for a shelf item, from what the shelf recorded (no disk access).
fn item_kind(item: &ShelfItem) -> FileKind {
    if item.is_dir {
        return FileKind::Folder;
    }
    item.path
        .extension()
        .and_then(|e| e.to_str())
        .map_or(FileKind::Other, |e| {
            kind_for_extension(&e.to_ascii_lowercase())
        })
}

fn file_name(path: &Path) -> String {
    arke_core::path::shown_name(path)
}

/// The folder an item is in, by name (a drive root keeps its full name, `D:\`).
fn folder_name(path: &Path) -> String {
    arke_core::path::folder_of(path).map_or_default(|folder| file_name(&folder))
}

impl Workspace {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    pub(super) fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        let view = self.active_view();
        if self.page_title(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx).current_path().map(Path::to_path_buf)
    }

    /// Runs a shelf action from the sidebar menu or buttons.
    pub(super) fn run_shelf_action(
        &mut self,
        action: &SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SidebarAction::ShelfToHere { is_move } => {
                if self.shelf_destination(cx).is_some() {
                    self.shelf_to_folder(*is_move, cx);
                }
            }
            SidebarAction::ShelfClear => {
                ShelfStore::global(cx).update(cx, ShelfStore::clear);
            }
            SidebarAction::ShelfRemove(path) => {
                let paths = self.sidebar.read(cx).shelf_items_with(path, cx);
                ShelfStore::global(cx).update(cx, |s, cx| s.remove_all(&paths, cx));
            }
            SidebarAction::ShelfOpen(path) => self.open_from_shelf(path, window, cx),
            SidebarAction::ShelfOpenTab => self.open_shelf_tab(window, cx),
            SidebarAction::ShelfReveal(path) => self.reveal_from_shelf(path, window, cx),
            _ => {}
        }
    }

    /// Copies or moves the items selected on the card, or all of them when none is, into the
    /// active tab's folder.
    fn shelf_to_folder(&self, is_move: bool, cx: &mut Context<Self>) {
        let paths = self.sidebar.read(cx).shelf.acts_on();
        self.active_view()
            .update(cx, |e, cx| e.shelf_to_here(&paths, is_move, cx));
    }

    /// "Copy here", "Move here" or "Clear shelf" as a command (#2203): the same as its button, and
    /// says why when there is nothing to do. A copy or move says what it did as any other does.
    pub(super) fn shelf_command(&mut self, action: &SidebarAction, cx: &mut Context<Self>) {
        let store = ShelfStore::global(cx);
        if store.read(cx).shelf().is_empty() {
            self.say(t!("shelf.nothing_held").into_owned(), cx);
            return;
        }
        if let SidebarAction::ShelfToHere { is_move } = *action {
            if self.shelf_destination(cx).is_none() {
                self.say(t!("shelf.no_folder").into_owned(), cx);
                return;
            }
            self.shelf_to_folder(is_move, cx);
        } else {
            store.update(cx, ShelfStore::clear);
            self.say(t!("shelf.cleared").into_owned(), cx);
        }
    }

    /// Says `text` on the active tab, or over the page that covers it, which has no place for it
    /// but a screen reader's.
    pub(super) fn say(&mut self, text: String, cx: &mut Context<Self>) {
        if self.page_title(self.active_view().entity_id()).is_some() {
            self.status_said.say(text);
        } else {
            self.active_view().update(cx, |view, cx| {
                view.notice.text = Some(text);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// "Show shelf" (#2203): the shelf opened in the sidebar, with the keyboard on its row; its
    /// items are the rows below. A hidden shelf shows again, and the collapsed sidebar opens over
    /// the content for as long as the keyboard is in it.
    pub(super) fn show_shelf(
        &mut self,
        _: &super::ShowShelf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if super::sidebar::section_hidden(SidebarSection::Shelf, cx) {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| crate::layout::set_hidden(st, crate::layout::Item::Shelf, false),
                    cx,
                );
            });
        }
        if !self.sidebar.read(cx).shelf_open {
            self.toggle_shelf(cx);
        }
        if self.sidebar_is_rail() {
            self.hold_peek(super::rail::Held::ForKeys, cx);
        }
        self.focus_sidebar_row(SHELF_ROW.into(), window, cx);
        // On its first item: they are above its button in the bottom row, below its row in the
        // list.
        self.sidebar.read(cx).go_to_shelf_item(0);
    }

    /// Goes to an item's folder in the active tab and selects it.
    fn reveal_from_shelf(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some((parent, name)) = arke_core::path::folder_and_name(path) else {
            return;
        };
        self.active_view().update(cx, |e, cx| {
            e.navigate_selecting(parent, arke_core::NavKind::New, Some(name.into()), cx);
        });
        self.focus_active(window, cx);
    }

    /// Shows or hides the card. Opening rechecks which items still exist; closing forgets which
    /// were selected, since a copy would then act on what isn't seen.
    pub(super) fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        let open = self.sidebar.update(cx, |s, cx| {
            s.shelf_open = !s.shelf_open;
            s.shelf_cue.fire();
            s.unselect_shelf(cx);
            s.shelf_open
        });
        if open {
            let fs = Arc::clone(&self.services.fs);
            ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
        }
        cx.notify();
    }

    /// The Shelf's button in the collapsed sidebar: its items need the full one's width, which
    /// opens over the content with them.
    pub(super) fn show_shelf_over(&mut self, cx: &mut Context<Self>) {
        if !self.sidebar.read(cx).shelf_open {
            self.toggle_shelf(cx);
        }
        self.sidebar.update(cx, |s, _| {
            s.peek.open_now();
        });
        cx.notify();
    }

    /// Opens the menu of the shelf's row, or of its button in the collapsed sidebar (#2018), at
    /// `position`: its own actions, then Hide and the sections to show again (#323).
    pub(super) fn open_shelf_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let items = self.shelf_menu(cx);
        self.open_sidebar_menu(position, items, cx);
    }

    pub(super) fn shelf_menu(&self, cx: &gpui::App) -> Vec<(SharedString, SidebarAction)> {
        let mut items = self.shelf_own_menu(cx);
        items.extend(section_menu(SidebarSection::Shelf, cx));
        items
    }

    fn shelf_own_menu(&self, cx: &gpui::App) -> Vec<(SharedString, SidebarAction)> {
        let any = ShelfStore::global_ref(cx).is_some_and(|s| !s.shelf().is_empty());
        let mut items = Vec::new();
        if any {
            items.push((
                t!("shelf.open_tab").into_owned().into(),
                SidebarAction::ShelfOpenTab,
            ));
        }
        items.extend(self.shelf_to_here_menu(cx));
        if any {
            items.push((
                t!("shelf.clear").into_owned().into(),
                SidebarAction::ShelfClear,
            ));
        }
        items
    }

    /// "Copy here" and "Move here", while there is something to copy and a folder to copy it to.
    fn shelf_to_here_menu(&self, cx: &gpui::App) -> Vec<(SharedString, SidebarAction)> {
        if self.shelf_destination(cx).is_none() || self.sidebar.read(cx).shelf.acts_on().is_empty()
        {
            return Vec::new();
        }
        vec![
            (
                t!("shelf.copy_here").into_owned().into(),
                SidebarAction::ShelfToHere { is_move: false },
            ),
            (
                t!("shelf.move_here").into_owned().into(),
                SidebarAction::ShelfToHere { is_move: true },
            ),
        ]
    }

    /// Files dropped on the Shelf row: add them and say so on the active tab.
    pub(super) fn add_to_shelf_from_drop(
        &mut self,
        items: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        let unknown = items.iter().any(|(_, is_dir)| !is_dir);
        self.active_view()
            .update(cx, |e, cx| e.add_dropped_to_shelf(items, cx));
        if unknown {
            let fs = Arc::clone(&self.services.fs);
            ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
        }
        cx.notify();
    }
}

/// The Shelf's row in the sidebar's list: what it does to the window's tabs goes through
/// [`Sidebar::on_window`].
impl Sidebar {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        if self.props.page_shown() {
            return None;
        }
        self.props
            .view
            .as_ref()?
            .read(cx)
            .current_path()
            .map(Path::to_path_buf)
    }

    /// The Shelf row and, when open, its card. `indent`: it stands under the favorites' list, so
    /// its icon lines up with theirs, after the tree's chevron box (#1028).
    pub(super) fn render_shelf(&self, indent: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(source) = self.props.view.as_ref().map(gpui::Entity::downgrade) else {
            return Vec::new();
        };
        let mut header = self.shelf_header(indent, cx);
        // The whole shelf drags out from its row.
        if !self.shelf.present.is_empty() {
            let kind = match ShelfStore::global(cx).read(cx).shelf().items() {
                [one] => item_kind(one),
                _ => FileKind::Other,
            };
            let dragged = DraggedFiles::from_shelf(
                source,
                ShelfDrag {
                    paths: Arc::clone(&self.shelf.present),
                    kind,
                },
            );
            header = header.on_drag(dragged, |dragged, grab, _, cx| {
                let preview = DragPreview::start(dragged, grab, cx);
                cx.new(|_| preview)
            });
        }
        let mut out = vec![header.into_any_element()];
        if !self.shelf_open {
            return out;
        }
        let list = self.list_scroll(self.keys.part());
        let room = card::Room::List(list.bounds().size.height);
        let card = self.shelf_card(room, cx).into_any_element();
        match self.cue_progress(&self.shelf_cue) {
            Some(t) => out.extend(crate::motion::drop_in(vec![card], t)),
            None => out.push(card),
        }
        out
    }

    /// The row's chevron, which turns when the row was just clicked, as a section's does.
    fn shelf_chevron(&self) -> AnyElement {
        let open = self.shelf_open;
        let cue = self.shelf_cue;
        let turning = cue.live_at(std::time::Instant::now()).then(|| cue.serial());
        let turn = move |t: f32| {
            gpui::Transformation::rotate(gpui::percentage(if open {
                0.25 * t
            } else {
                0.25 * (1. - t)
            }))
        };
        let glyph = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle());
        match turning {
            Some(serial) => glyph
                .with_animation(
                    ("shelf-chev", serial),
                    crate::motion::fast(),
                    move |s, t| s.with_transformation(turn(t)),
                )
                .into_any_element(),
            None => glyph.with_transformation(turn(1.)).into_any_element(),
        }
    }

    fn shelf_header(&self, indent: bool, cx: &gpui::App) -> Stateful<gpui::Div> {
        let open = self.shelf_open;
        let held = ShelfStore::global_ref(cx).map_or(0, |s| s.shelf().len());
        let glyph = self.shelf_chevron();
        let (lead, trail) = if indent {
            (Some(glyph), None)
        } else {
            (None, Some(glyph))
        };
        let header = div()
            .id("shelf-row")
            .debug_selector(|| "shelf-row".to_owned())
            .a11y(gpui::Role::Button, t!("shelf.title"))
            // Expand and Collapse are the row's own (`nav_row`).
            .aria_expanded(open)
            // Where the layout editor finds the Shelf (`layout/marks.rs`).
            .map(|d| {
                use crate::layout::marks::{Mark, mark};
                mark(d, Mark::Item(crate::layout::Item::Shelf))
            })
            .relative()
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .group("shelf-row")
            .gap(theme::s_4())
            // A section of its own has its icon where the other top-level rows have theirs
            // (Home, the headings: the row's 8 px); under the favorites it keeps the tree's
            // chevron box before the icon, so the icon lines up with the favorites' (#1028).
            .pl(if indent { theme::s_4() } else { theme::s_8() })
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .children(lead.map(|glyph| {
                div()
                    .size(theme::s_20())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(glyph)
            }))
            .child(
                svg()
                    .debug_selector(|| "shelf-icon".to_owned())
                    .path(Icon::Shelf.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(Self::shelf_label(open, trail))
            .when(held > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(arke_core::format::format_count(held)),
                )
            })
            // Explains itself until it's in use.
            .when(held == 0, |d| {
                d.tooltip(crate::workspace::tooltip(shelf_tip(cx)))
            })
            .on_click(self.on_window(|this, _: &ClickEvent, _, cx| this.toggle_shelf(cx)))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    this.open_shelf_menu(e.position, cx);
                }),
            )
            // Files dropped here join the shelf; nothing is copied or moved.
            .drop_target(Workspace::shelf_drop_place(
                "shelf-row",
                self.workspace.clone(),
            ));
        self.nav_row(
            header,
            SHELF_ROW.into(),
            false,
            || NavRow {
                depth: 0,
                expanded: Some(open),
                open: Rc::new(|this, _, cx| this.toggle_shelf(cx)),
                expand: Some(Rc::new(move |this, want, cx| {
                    if want != open {
                        this.toggle_shelf(cx);
                    }
                })),
                menu: Some(Rc::new(|this, cx| this.shelf_menu(cx))),
                pin: None,
                section: Some(crate::layout::Item::Shelf),
            },
            self.workspace.clone(),
        )
    }

    /// The row's name, with the chevron following it, as on a heading: seen on hover, and always
    /// while the shelf is closed.
    fn shelf_label(open: bool, chevron: Option<AnyElement>) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .pl(theme::s_4())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(t!("shelf.title").into_owned()),
            )
            .children(chevron.map(|glyph| {
                div()
                    .h(theme::h_row_side())
                    .ml(theme::s_4())
                    .flex()
                    .flex_none()
                    .items_center()
                    .when(open, |d| {
                        d.invisible()
                            .group_hover("shelf-row", gpui::Styled::visible)
                    })
                    .child(glyph)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn names_and_folders() {
        assert_eq!(file_name(Path::new(r"C:\a\b.txt")), "b.txt");
        assert_eq!(folder_name(Path::new(r"C:\a\b.txt")), "a");
        assert_eq!(folder_name(Path::new(r"D:\b.txt")), r"D:\");
        let item = ShelfItem::new(PathBuf::from(r"C:\a\photo.JPG"), false);
        assert_eq!(item_kind(&item), FileKind::Image);
        let dir = ShelfItem::new(item.path, true);
        assert_eq!(item_kind(&dir), FileKind::Folder);
    }
}
