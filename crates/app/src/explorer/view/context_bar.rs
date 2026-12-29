// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The pane row's controls: the search box the top bar places, and the context bar's folder and
//! selection actions, view switcher, Copy/Move to the other pane, what folds into "⋯", and the
//! info text about the folder or selection.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::format::format_count;
use arke_core::search::MAX_HITS;
use arke_remote::mtp::Access;
use gpui::{
    AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels, SharedString,
    Window, div, prelude::*, px, svg,
};

use super::super::drop_policy::Target as DropTarget;
use super::super::enter::{into_zip, is_zip};
use super::super::filters::unread_info;
use super::super::fold::{self, Info, RowLayout, RowParts, SelectionLayout, SelectionParts};
use super::super::layout;
use super::super::ops::DeletePermanently;
use super::super::tagging::missing_info;
use super::super::toolbar::ToolbarStop as _;
use super::super::{
    Added, CopyFiles, CutFiles, DeleteFiles, DropPlace, Explorer, ExplorerEvent, NewFolder,
    OpenSelected, PasteFiles, RenameFile, TakesDrops as _, ViewColumns, ViewDetails, ViewMode,
};
use super::Tone;
use super::buttons::{vertical_divider, view_segment as segment};
use super::cells::lists_shares;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::layout::Item;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// Below this pane width context bar buttons show icons only
fn compact_bar() -> gpui::Pixels {
    crate::theme::width_for_text(860.)
}
/// Below this pane width "Copy to/Move to the other side" show icons only (split view)
fn peer_labels_min() -> gpui::Pixels {
    crate::theme::width_for_text(600.)
}

impl Explorer {
    /// The search box at `width` (see [`super::super::top_bar`]). At the width of a button it
    /// shows only its magnifier until clicked (or Ctrl+F). Its conditions are tokens before the
    /// text, counted in one when the box is too narrow for them (`search_tokens.rs`).
    ///
    /// `in_path`: drawn in the pane's path box (tabs in the title bar), which it fills: the scope
    /// chip ("Downloads ▾") starts it and a × ends it that clears the search and brings the path
    /// back; it has no magnifier and doesn't move the window when dragged.
    #[expect(
        clippy::too_many_lines,
        reason = "one box in two places, the title row and the path box"
    )]
    pub(in crate::explorer) fn render_filter_box(
        &mut self,
        state: layout::SearchBox,
        width: Pixels,
        in_path: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = state == layout::SearchBox::Typing;
        let active = !self.query.is_empty() || self.searching() || self.search.waiting.is_some();
        let collapsed = !in_path && width <= theme::h_ctl();
        // Not in use but holding text: it shows from its start and ends in "…"; the tooltip has
        // all of it.
        let summary = !focused && !collapsed && !self.query.is_empty();
        // The text after the tokens.
        let typed = SharedString::from(self.filter_input.read(cx).text().to_owned());
        let counted = !self.filter_terms.is_empty()
            && !self.tokens_fit(width, self.search_chrome_width(window), window, cx);
        let tokens = if collapsed {
            None
        } else {
            self.render_tokens(counted, cx)
        };
        // In the path box the scope chip leads, always shown, and opens the search panel.
        let lead_chip = if in_path {
            self.render_scope_chip(focused, true, cx)
        } else {
            None
        };
        let filter_box = div()
            .id("filter-box")
            .debug_selector(move || {
                if in_path {
                    "path-search-box".to_owned()
                } else {
                    "filter-box".to_owned()
                }
            })
            // In the path box: read as where it searches ("Search in Downloads").
            .when(in_path, |d| {
                d.a11y_lazy(gpui::Role::Group, || self.search_in_label())
            })
            .key_context("FilterBar")
            .on_action(cx.listener(Self::filter_to_list))
            // Backspace at the start of the text takes the last token.
            .capture_action(
                cx.listener(|this, _: &crate::text_input::Backspace, _, cx| {
                    if this.backspace_into_tokens(cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .w_full()
            .map(|d| Self::search_box_presses(d, collapsed, summary, !in_path, cx))
            .overflow_hidden()
            .when(collapsed, |d| {
                d.tooltip_below(if self.query.is_empty() {
                    crate::commands::with_key(t!("filter.placeholder"), "focus_filter", cx)
                } else {
                    self.query.clone()
                })
            })
            .when(summary, |d| d.tooltip_below(self.query.clone()))
            .h(theme::h_ctl())
            .flex()
            .items_center()
            .gap(theme::s_6())
            .when(collapsed, gpui::Styled::justify_center)
            .when(!collapsed && !in_path, |d| d.pl(theme::s_12()).pr(theme::s_4()))
            // The path bar's padding, so the chip sits where the breadcrumbs start.
            .when(in_path, |d| d.px(theme::s_4()))
            .rounded(theme::r_8())
            .border_1()
            .map(|d| {
                let (fill, line) = crate::components::search_field(focused, active);
                d.bg(fill).border_color(line)
            })
            .children(lead_chip)
            .when(!in_path, |d| {
                d.child(
                    svg()
                        .path(Icon::Search.path())
                        .size(theme::icon())
                        .flex_none()
                        .text_color(if active {
                            theme::text_muted()
                        } else {
                            theme::text_subtle()
                        }),
                )
            })
            .children(tokens)
            // Clip overflowing text so it doesn't draw under the scope chip.
            .when(!collapsed, |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when(summary, |d| {
                            d.relative()
                                .truncate()
                                .text_color(theme::text())
                                .child(self.search_summary_measure())
                                .child(typed)
                        })
                        .when(!summary, |d| d.child(self.filter_input.clone())),
                )
            })
            .when(!self.query.is_empty() && !collapsed && !in_path, |d| {
                d.child(Self::filter_clear(cx))
            })
            .when(!collapsed, |d| {
                d.children(self.render_contents_chip(focused, cx))
            })
            // Scope other than "this folder": show it on the right.
            .when(!collapsed && !in_path, |d| {
                d.children(self.render_scope_chip(focused, false, cx))
            })
            // In the path box: the × that clears the search and brings the path back.
            .when(in_path, |d| d.child(Self::path_search_close(cx)));
        let filter_box = Self::bind_scope_actions(filter_box, cx);
        div()
            .relative()
            .when(in_path, |d| d.flex_1().min_w_0())
            .when(!in_path, |d| d.flex_none().w(width).min_w(theme::h_ctl()))
            .child(filter_box)
            // While the box has focus, the scope strip shows below (this folder / subfolders / this
            // PC). It collapses once typing starts so it doesn't cover the list (Alt+Down or the
            // scope chip reopens it).
            // Not while the box's edit menu is open (right-click on the empty box): the menu is
            // what was asked for.
            .when(
                focused
                    && !self.shows_shelf()
                    && !self.panel.dismissed
                    && (self.query.is_empty() || self.panel.strip_open)
                    && !self.filter_input.read(cx).menu_open(),
                |d| d.child(self.render_scope_strip(width, window, cx)),
            )
    }

    /// The × in the filter box: clear the text and go back to "this folder".
    fn filter_clear(cx: &mut Context<Self>) -> impl IntoElement {
        crate::components::IconButton::new("filter-clear", Icon::Close, t!("a11y.clear_filter"))
            .size(crate::components::IconButtonSize::Small)
            .into_div()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.reset_filter(cx);
                window.focus(&this.list_focus, cx);
                cx.notify();
            }))
    }

    // ───────────────────────── Context bar ─────────────────────────

    /// Shorter texts in the pane row (in split view or when the pane is narrow).
    pub(in crate::explorer) fn compact_bar(&self) -> bool {
        self.pane.split || self.measured.bar_width < compact_bar()
    }

    /// With nothing selected, the pane row's end before the view buttons: paste and new folder.
    /// The folder's item count is in the status row under the list (#528).
    pub(in crate::explorer) fn render_folder_actions(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = div()
            .relative()
            .child(self.info_probe())
            .flex()
            .min_w_0()
            // Squeezed past its buttons (a small window at a large scale): cut off, rather than
            // drawn over the view buttons.
            .overflow_hidden()
            .items_center()
            .gap(theme::s_4())
            .child(self.render_folder_buttons(compact, cx));
        Self::bar_space(row, cx).into_any_element()
    }

    /// Whether paste (the clipboard holds files) and new folder are drawn with nothing selected:
    /// a folder is loaded, not a server's share list (it takes no new items), and not searched.
    /// An archive that can't be changed takes nothing: the one being opened counts, as for paste,
    /// while the folder before it is still listed (its password may be asked for meanwhile).
    pub(crate) fn folder_buttons(&self) -> (bool, bool) {
        (
            self.lists_a_folder() && self.can_paste_here(),
            self.can_new_folder(),
        )
    }

    /// A folder's own items are listed: not a server's share list, and not searched.
    fn lists_a_folder(&self) -> bool {
        self.model.is_some() && !lists_shares(self.current_path()) && !self.search.mode
    }

    /// Whether "New folder" is drawn, with or without a selection (#2385). Apart from paste, so
    /// the selection's row doesn't ask the clipboard.
    fn can_new_folder(&self) -> bool {
        let takes = self.device_allows_here().is_none_or(|allows| allows.create);
        let fixed = self
            .display_path()
            .is_some_and(|opening| self.fixed_archive(opening).is_some());
        self.lists_a_folder() && !fixed && takes
    }

    /// With a selection, "New folder" is the first of the pane row's buttons to move into "⋯",
    /// whose menu (the selection's) has to offer it then.
    pub(in crate::explorer) fn new_folder_folded(&self, row: &RowLayout) -> bool {
        row.selection.is_some_and(|selection| selection.hidden > 0)
            && self.selection_order().first() == Some(&Act::NewFolder)
    }

    /// The folder listed is in an archive that can't be changed.
    fn in_fixed_archive(&self) -> bool {
        self.current_path()
            .is_some_and(|here| self.fixed_archive(here).is_some())
    }

    /// What the device the folder shown is on said it allows there (#737); `None` off devices,
    /// and before it was asked.
    fn device_allows_here(&self) -> Option<Access> {
        let here = self.current_path()?;
        crate::remote_shell::device_allows(&self.services.remotes, here)
    }

    /// "Extract" in an archive, where File Explorer has "Extract all".
    fn extract_button(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.archive_to_extract()?;
        let button = action_button(
            "extract-all",
            Icon::Zip,
            t!("ctx.extract"),
            Tone::Normal,
            compact,
            cx.listener(|this, _: &ClickEvent, _, cx| this.extract_all(cx)),
        );
        Some(button.into_any_element())
    }

    /// Whether Paste has something for this folder: files, or a picture or text to make a file of
    /// (#675), which a remote folder can't take. An archive that can't be changed takes neither.
    pub(in crate::explorer) fn can_paste_here(&self) -> bool {
        match self.display_path() {
            Some(dir) => self.can_paste_into(dir),
            None => self.services.shell.clipboard_can_paste(),
        }
    }

    /// The pane bar's actions drawn now, before the user's arrangement leaves any out: the
    /// selection's, or paste and new folder.
    pub(in crate::explorer) fn actions_present(&self) -> Vec<Item> {
        if !self.search.mode && !self.selection.is_empty() {
            let mut items: Vec<Item> = self.selection_acts().map(Act::item).collect();
            items.dedup();
            return items;
        }
        let (paste, new_folder) = self.folder_buttons();
        [(paste, Item::Paste), (new_folder, Item::NewFolder)]
            .into_iter()
            .filter_map(|(drawn, item)| drawn.then_some(item))
            .collect()
    }

    /// The folder's info that never folds: the comparison's chip, paste and new folder (in the
    /// order arranged, unless hidden), measured for the row (#474).
    fn render_folder_buttons(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_paste, can_new) = self.folder_buttons();
        let mut buttons: Vec<AnyElement> = Vec::new();
        for item in &self.display.bar.actions {
            if !self.display.bar.shows(*item) {
                continue;
            }
            match item {
                Item::Paste if can_paste => buttons.push(self.bar_item(
                    Item::Paste,
                    action_button(
                        "paste",
                        Icon::Paste,
                        t!("ctx.paste"),
                        Tone::Normal,
                        compact,
                        cx.listener(|this, _: &ClickEvent, w, cx| {
                            this.paste_files(&PasteFiles, w, cx);
                        }),
                    ),
                    cx,
                )),
                // Regular button, not accent: new folder isn't common enough to be the loudest
                // thing on screen.
                Item::NewFolder if can_new => {
                    let button = new_folder_button(compact, cx);
                    buttons.push(self.bar_item(Item::NewFolder, button, cx));
                }
                _ => {}
            }
        }
        div()
            .relative()
            .child(slot_probe(&self.row_slots.rest))
            .flex()
            .min_w_0()
            .items_center()
            .gap(theme::s_4())
            .children(self.render_compare_chip(cx))
            .children(self.extract_button(compact, cx))
            .children(buttons)
    }

    /// View tools: sort, details/icons/columns with the view options flyout, synchronized
    /// browsing and compare (split view), preview pane, split, in the order arranged and without
    /// the hidden ones (`layout.rs`). Sort, the switcher and the dual pane toggles fold as `fold`
    /// says (#474): the switcher gives way to the view options button alone, Sort and the toggles
    /// move into "⋯" (the selection's, or one here with nothing selected), which stays first. The
    /// preview and split toggles never fold; they are measured with the rest
    /// ([`Self::row_layout`] counts them in).
    pub(in crate::explorer) fn render_view_controls(
        &self,
        fold: &RowLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bar = &self.display.bar;
        // Split panes are half width: the switcher is always folded into the view options button
        // there (the flyout has the same choices), leaving room for Copy to/Move to. Hidden, View
        // options stands in for it too.
        let switcher = fold.switcher() && !self.pane.split && bar.shows(Item::View);
        let mut tools: Vec<AnyElement> = Vec::new();
        if fold.tools_more() {
            tools.push(more_button("row-more", cx).into_any_element());
        }
        for item in &bar.tools {
            let shown = bar.shows(*item);
            match item {
                // Search results keep their own order (relevance, or their headers).
                Item::Sort if shown && !self.search.mode && !fold.sort_folded() => {
                    let sort = self.render_sort_options(window, cx);
                    tools.push(self.bar_item(Item::Sort, sort, cx));
                }
                Item::View if switcher => {
                    let views = self.render_view_switcher(window, cx).into_any_element();
                    tools.push(self.bar_item(Item::View, views, cx));
                }
                // View options, which is never hidden: its right click is the bar's own menu.
                Item::View => tools.push(self.render_view_options(false, window, cx)),
                Item::Sync
                    if shown
                        && self.pane.pair_toggles
                        && self.pane.syncable
                        && !fold.toggles_folded() =>
                {
                    let sync = self.render_sync_toggle(cx);
                    tools.push(self.bar_item(Item::Sync, sync, cx));
                }
                Item::Compare if shown && self.pane.pair_toggles && !fold.toggles_folded() => {
                    let compare = self.render_compare_toggle(cx);
                    tools.push(self.bar_item(Item::Compare, compare, cx));
                }
                Item::Preview if shown => {
                    let preview = preview_button(self.display.preview_pane, cx);
                    tools.push(self.bar_item(Item::Preview, preview, cx));
                }
                Item::Split if shown => {
                    let pane = cx.entity().downgrade();
                    let place = DropPlace::new(DropTarget::Split, Self::drop_tab(cx))
                        .key("split-button")
                        .on_add(move |added, _, cx| {
                            if let Added::Beside(folders) = added {
                                let _ = pane.update(cx, |_, cx| {
                                    cx.emit(ExplorerEvent::OpenBeside { folders });
                                });
                            }
                        });
                    let split = split_button(
                        self.pane.beside,
                        place,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(ExplorerEvent::ToggleSplit);
                        }),
                        cx,
                    );
                    tools.push(self.bar_item(Item::Split, split, cx));
                }
                _ => {}
            }
        }
        let tools = div()
            .relative()
            .child(self.tools_probe())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .children(tools);
        Self::bar_space(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .child(tools),
            cx,
        )
        .id("view-tools")
    }

    /// Details, List, Icons, Columns and the photo wall, with the view options flyout's chevron at
    /// the end.
    fn render_view_switcher(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The shared segmented control, as the search scope strip: a recessed track with the
        // current view raised in it.
        crate::components::Segmented::new()
            .into_div()
            .debug_selector(|| "view-switcher".to_owned())
            .flex_none()
            .items_center()
            .child(segment(
                "view-details",
                Icon::ViewList,
                self.view_mode == ViewMode::Details,
                crate::commands::with_key(t!("ctx.view_details"), "view_details", cx),
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.view_details(&ViewDetails, w, cx);
                }),
            ))
            .child(segment(
                "view-list",
                Icon::ViewFlow,
                self.view_mode == ViewMode::List,
                crate::commands::with_key(t!("ctx.view_list"), "view_list", cx),
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.view_list(&super::super::ViewList, w, cx);
                }),
            ))
            .child(segment(
                "view-icons",
                Icon::ViewGrid,
                self.view_mode == ViewMode::Icons,
                self.icons.size.tooltip(cx),
                cx.listener(|this, _: &ClickEvent, _, cx| this.show_icons(cx)),
            ))
            .child(segment(
                "view-columns",
                Icon::ViewColumns,
                self.view_mode == ViewMode::Columns,
                t!("ctx.view_columns"),
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.view_columns(&ViewColumns, w, cx);
                }),
            ))
            .child(segment(
                "view-photos",
                Icon::ViewPhotos,
                self.view_mode == ViewMode::Photos,
                crate::commands::with_key(t!("ctx.view_photos"), "view_photos", cx),
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.view_photos(&super::super::ViewPhotos, w, cx);
                }),
            ))
            .child(self.render_view_options(true, window, cx))
    }

    /// A click on a Delete button: Shift deletes permanently after asking, as in File Explorer.
    fn delete_clicked(&mut self, e: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.modifiers().shift {
            self.delete_permanently(&DeletePermanently, w, cx);
        } else {
            self.delete_files(&DeleteFiles, w, cx);
        }
    }

    /// The selection's buttons in the pane row, and "New folder" with them (#2385), drawn as
    /// `layout` says (see [`Self::row_layout`]).
    /// How many are selected and their size are in the status row under the list (#528).
    pub(in crate::explorer) fn render_selection_actions(
        &self,
        layout: SelectionLayout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Split view with both sides on different folders: Copy to/Move to take the room of the
        // regular buttons. Same folder: they'd copy items onto themselves, so they're left out and
        // the regular buttons come back. The ones the user hid aren't drawn at all.
        let order = self.selection_order();
        if layout.folded() {
            return self.render_folded_selection(cx);
        }
        let shows = |act: Act| {
            order
                .iter()
                .position(|a| *a == act)
                .is_some_and(|ix| layout.shows(ix))
        };
        let actions = &self.display.bar.actions;
        // The divider that ends Copy to/Move to goes only between them and what follows.
        let after_peer = actions
            .iter()
            .skip_while(|item| **item != Item::Peer)
            .skip(1)
            .filter_map(|item| Act::of(*item))
            .any(&shows)
            || layout.more();
        let mut row = div()
            .debug_selector(|| "selection-actions".to_owned())
            .relative()
            .child(self.info_probe())
            .flex()
            .min_w_0()
            .items_center()
            .gap(theme::s_4())
            .overflow_hidden();
        for item in actions {
            if *item == Item::Peer {
                if let Some(peer) = self.render_peer_actions(
                    layout.labels,
                    (shows(Act::CopyToPeer), shows(Act::MoveToPeer)),
                    after_peer,
                    cx,
                ) {
                    row = row.child(self.bar_item(Item::Peer, peer, cx));
                }
            } else if let Some(button) = Act::of(*item)
                .filter(|act| shows(*act))
                .and_then(|act| self.selection_button(act, cx))
            {
                row = row.child(self.bar_item(*item, button, cx));
            }
        }
        Self::bar_space(
            row
                // The buttons that didn't fit, in the selection's menu.
                .when(layout.more(), |d| d.child(more_button("sel-more", cx))),
            cx,
        )
        .into_any_element()
    }

    /// The selection's buttons in the order they move into "⋯" ([`hide_order`]): of items in an
    /// archive that can't be changed, only the ones that leave it alone. "New folder" acts on
    /// the folder, so it has the folder's own condition.
    fn selection_acts(&self) -> impl Iterator<Item = Act> + use<> {
        let fixed = self.in_fixed_archive();
        let allows = self.device_allows_here();
        let can_new = self.can_new_folder();
        hide_order(self.peer_target().is_some(), self.selection.len())
            .iter()
            .copied()
            .filter(move |act| *act != Act::NewFolder || can_new)
            .filter(move |act| !fixed || !act.changes())
            .filter(move |act| allows.is_none_or(|allows| act.allowed_by(allows)))
    }

    /// [`Self::selection_acts`] without the ones the user hid.
    fn selection_order(&self) -> Vec<Act> {
        self.selection_acts()
            .filter(|act| self.display.bar.shows(act.item()))
            .collect()
    }

    /// One of the selection row's regular buttons: New folder, Open, Cut, Copy, Rename or
    /// Delete. Next to Copy to/Move to there are no Open, Cut, Copy and Rename buttons: Enter,
    /// Ctrl+X, Ctrl+C, F2 and the context menu still work.
    #[expect(
        clippy::unused_self,
        reason = "called like the pane bar's other parts, on the pane"
    )]
    fn selection_button(&self, act: Act, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Action buttons are always icon-only to keep the bar uncluttered.
        let compact = true;
        Some(match act {
            Act::NewFolder => new_folder_button(compact, cx),
            Act::Open => action_button(
                "sel-open",
                Icon::ArrowRight,
                t!("sel.open"),
                Tone::Normal,
                compact,
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.open_selected(&OpenSelected, w, cx);
                }),
            )
            .into_any_element(),
            Act::Cut => action_button(
                "sel-cut",
                Icon::Cut,
                t!("sel.cut"),
                Tone::Normal,
                compact,
                cx.listener(|this, _: &ClickEvent, w, cx| this.cut_files(&CutFiles, w, cx)),
            )
            .into_any_element(),
            Act::Copy => action_button(
                "sel-copy",
                Icon::Copy,
                t!("sel.copy"),
                Tone::Normal,
                compact,
                cx.listener(|this, _: &ClickEvent, w, cx| this.copy_files(&CopyFiles, w, cx)),
            )
            .into_any_element(),
            Act::Rename => action_button(
                "sel-rename",
                Icon::Rename,
                t!("sel.rename"),
                Tone::Normal,
                compact,
                cx.listener(|this, _: &ClickEvent, w, cx| {
                    this.rename_file(&RenameFile, w, cx);
                }),
            )
            .into_any_element(),
            Act::Delete => action_button(
                "sel-delete",
                Icon::Trash,
                t!("sel.delete"),
                Tone::Danger,
                compact,
                cx.listener(Self::delete_clicked),
            )
            .into_any_element(),
            // Drawn together, with their divider (`render_peer_actions`).
            Act::MoveToPeer | Act::CopyToPeer => return None,
        })
    }

    /// The widths the selection's layouts are made of (see [`fold`]), from the tokens they are
    /// drawn with: the buttons in `order` and, in split view (`peer`), what Copy to/Move to's
    /// labels add.
    fn selection_parts(
        &self,
        order: &[Act],
        peer: Option<&Path>,
        window: &Window,
    ) -> SelectionParts {
        let divider = px(1.) + theme::s_4() * 2.;
        let icon_button = theme::s_6() * 2. + theme::icon();
        // Outlined: a 1 px border on each side.
        let outlined = theme::s_8() * 2. + theme::icon() + px(2.);
        let buttons = order
            .iter()
            .map(|act| {
                let w = match act {
                    Act::MoveToPeer => outlined,
                    // With the divider that ends Copy to/Move to, 4 px after them.
                    Act::CopyToPeer => outlined + theme::s_4() + divider,
                    _ => icon_button,
                };
                f32::from(w)
            })
            .collect();
        let labels = peer
            .filter(|_| self.measured.paper_width >= peer_labels_min())
            .map_or(px(0.), |peer| {
                let name = peer_name(peer);
                [
                    t!("sel.copy_to", name = name),
                    t!("sel.move_to", name = name),
                ]
                .iter()
                .map(|label| {
                    let text = super::super::top_bar::text_width(
                        label,
                        theme::fs_12(),
                        gpui::FontWeight::NORMAL,
                        window,
                    )
                    .ceil();
                    // The gap between the icon and the label.
                    theme::s_6() + text
                })
                .fold(px(0.), |sum, w| sum + w)
            });
        SelectionParts {
            buttons,
            labels: f32::from(labels),
            more: f32::from(theme::h_ctl_sm()),
            gap: f32::from(theme::s_4()),
        }
    }

    /// How the pane row fits next to the path bar's share of it (#388, #474, #528): the view
    /// switcher gives way to the view options button, Sort moves into "⋯", the selection's
    /// buttons move into "⋯" one at a time (see [`fold`]). The share comes from the pane's width
    /// alone ([`Self::path_bar_share`]), so the folder shown, deep or not, changes nothing here;
    /// the path bar collapses levels in whatever box it gets. The room is what the path bar, the
    /// row's info (the folder's buttons or the selection's) and the view tools that fold took on
    /// the last frame: their sum doesn't change with what they show, so the choice settles at
    /// once. With nothing selected the info stays as wide as it was drawn. Before the row was
    /// laid out, the pane's width decides between everything and everything folded.
    pub(in crate::explorer) fn row_layout(&self, selecting: bool, window: &Window) -> RowLayout {
        let info = if selecting {
            let peer = self.peer_target();
            let order = self.selection_order();
            Info::Selection(self.selection_parts(&order, peer, window))
        } else {
            Info::Folder {
                rest: f32::from(self.row_slots.rest.get()),
            }
        };
        let bar = &self.display.bar;
        // A toggle (synchronized browsing, compare, preview, split): 28 px, and the gap before it.
        let toggle = theme::s_6() * 2. + theme::icon() + theme::s_4();
        // Synchronized browsing and compare (the last pane of a split tab), unless hidden. A
        // pinned tab has no synchronized browsing.
        let toggles = if self.pane.pair_toggles {
            let sync = self.pane.syncable && bar.shows(Item::Sync);
            let n = u8::from(sync) + u8::from(bar.shows(Item::Compare));
            toggle * f32::from(n)
        } else {
            px(0.)
        };
        // The preview and split toggles, which never fold, unless hidden.
        let fixed = toggle
            * f32::from(u8::from(bar.shows(Item::Preview)) + u8::from(bar.shows(Item::Split)));
        // The view options button: padding, the view's icon, a gap and the chevron.
        let view = theme::s_6() * 2. + theme::icon() + theme::s_2() + theme::icon_sm();
        let parts = RowParts {
            // Padding, Details, List, Icons, Columns and Photos, the chevron, 2 px apart; View
            // options alone in a split pane or with the switcher hidden.
            switcher: f32::from(
                (if self.pane.split || !bar.shows(Item::View) {
                    view
                } else {
                    theme::s_2() * 2.
                        + theme::scaled_px(28.) * 5.
                        + theme::s_20()
                        + theme::s_2() * 5.
                }) + fixed,
            ),
            view: f32::from(view + fixed),
            // As wide as the view options button, and a gap.
            sort: if self.search.mode || !bar.shows(Item::Sort) {
                0.
            } else {
                f32::from(view + theme::s_4())
            },
            toggles: f32::from(toggles),
            more: f32::from(theme::h_ctl_sm() + theme::s_4()),
            info,
        };
        let path = self.path_bar.slot.get();
        if path <= px(0.) {
            self.path_bar.set_ahead(None);
            self.row_slots.drawn.set(None);
            let needs = if self.pane.split { 600. } else { 720. };
            let room = if selecting && self.measured.paper_width < theme::scaled_px(needs) {
                0.
            } else {
                f32::INFINITY
            };
            return fold::row_layout(room, 0., &parts);
        }
        let (info, tools) = (self.row_slots.info.get(), self.row_slots.tools.get());
        // Added up in the screen's pixels, whole numbers: at 125 % the widths have fractions that
        // f32 doesn't hold, and the same room came to a hair more or less depending on how the
        // three shared it. Where the row fits to the pixel, that went back and forth between two
        // layouts for ever (#3042).
        let scale = window.scale_factor();
        let [path, info, tools] = [path, info, tools].map(f32::from);
        let on_screen = [path, info, tools].map(|width| (width * scale).round());
        let room = on_screen.iter().sum::<f32>() / scale;
        let share = self.path_bar_share();
        let layout = fold::row_layout(room, share, &parts);
        // What the path bar gets in this frame: the measured slot moved by what the info and the
        // tools take now against what they took when it was measured. The measured width alone
        // is a frame late whenever the info changes (going up selects the folder left), and
        // the levels of a long path folded for the old width in that frame (#2129). A squeezed
        // row isn't predicted: its slot is the pane's own minimum.
        let ahead = if layout.squeezed {
            self.row_slots.drawn.set(None);
            None
        } else {
            let (info_w, tools_w) = parts.widths(&layout);
            let now = info_w.ceil() + tools_w.ceil();
            // What is left of the room the three shared last frame, as measured, once the info
            // and the tools take what they take now. Not moved by an estimate of what they took
            // before: that one's rounding and what the estimate leaves out moved the levels a
            // step at some widths. Not predicted after a squeezed frame, whose slot wasn't the
            // room's remainder.
            self.row_slots
                .drawn
                .replace(Some(now))
                .map(|_| px((room - now).max(0.)))
        };
        self.path_bar.set_ahead(ahead);
        // Once per change: the row draws on every hover.
        let seen = (path, info, tools, share, layout);
        if log::log_enabled!(target: "arke::fold", log::Level::Debug)
            && self.row_slots.logged.replace(Some(seen)) != Some(seen)
        {
            let (info_width, tools_width) = parts.widths(&layout);
            log::debug!(
                target: "arke::fold",
                "room {room} = path slot {path} + info {info} + tools {tools}; path bar's share \
                 {share}, info {info_width} and tools {tools_width} wide: {layout:?}",
            );
        }
        layout
    }

    /// The width the path bar keeps in this pane's row, whatever folder it shows (#528): see
    /// [`fold::path_bar_width`], from the pane's width with the preview pane it spans.
    pub(super) fn path_bar_share(&self) -> f32 {
        fold::path_bar_width(
            f32::from(self.measured.bar_width),
            f32::from(theme::scaled_px(1.)),
        )
    }

    /// Tests: the width the path bar keeps in this pane's row.
    #[cfg(test)]
    pub(crate) fn path_bar_share_for_test(&self) -> Pixels {
        px(self.path_bar_share())
    }

    /// Tests: the pane row's slots and what its layout was decided from, to say why a row came
    /// out as it did.
    #[cfg(test)]
    pub(crate) fn row_debug_for_test(&self) -> String {
        format!(
            "path slot {:?}, info {:?}, tools {:?}; {:?}",
            self.path_bar.slot.get(),
            self.row_slots.info.get(),
            self.row_slots.tools.get(),
            self.row_fold,
        )
    }

    /// Records the width of the pane row's info (the folder's or the selection's buttons) for
    /// [`Self::row_layout`], drawing once more when it changed, as the path bar's slot does
    /// (they change together, so this adds no frame of its own).
    fn info_probe(&self) -> impl IntoElement + use<> {
        slot_probe(&self.row_slots.info)
    }

    /// Records the width of the view tools that fold ("⋯", Sort, the view switcher or button) for
    /// [`Self::row_layout`], as [`Self::info_probe`] does.
    fn tools_probe(&self) -> impl IntoElement + use<> {
        slot_probe(&self.row_slots.tools)
    }

    /// The selection's "⋯" or the view tools' was pressed: the menu it opens has what the row
    /// folded into it. The selection's menu gets "Sort by" while Sort is folded (#474); the
    /// folder's background menu has it anyway.
    pub(super) fn open_more_menu(
        &mut self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_early_menu();
        self.row_fold.menu_from_more = true;
        self.open_context_menu(position, window, cx);
        self.row_fold.menu_from_more = false;
    }

    /// The selection in a narrow pane: "⋯" alone, which opens the selection's context menu under
    /// it: open, cut, copy, rename, delete, copy or move to the other side are all there.
    fn render_folded_selection(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .debug_selector(|| "selection-actions".to_owned())
            .relative()
            .child(self.info_probe())
            .flex()
            .flex_none()
            .items_center()
            .child(more_button("sel-more", cx))
            .into_any_element()
    }

    /// The other pane's folder, when copying or moving there makes sense: split view with the other
    /// side somewhere else. Both sides on the same folder would copy items onto themselves.
    fn peer_target(&self) -> Option<&Path> {
        let peer = self.pane.peer.as_deref()?;
        (self.current_path() != Some(peer)).then_some(peer)
    }

    /// Split view: "Copy to/Move to the other side", naming the destination, as far as they are
    /// drawn (`copy`, `moves`; the rest is in "⋯"), and the divider that ends them while
    /// something follows (`divider`). In a narrow pane they show only their icons (the tooltip
    /// still names the destination), since a label cut down to "…" says nothing.
    fn render_peer_actions(
        &self,
        labels: bool,
        (copy, moves): (bool, bool),
        divider: bool,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let name = peer_name(self.peer_target().filter(|_| copy || moves)?);
        Some(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(theme::s_4())
                .when(copy, |d| {
                    d.child(peer_button(
                        "sel-copy-peer",
                        Icon::Copy,
                        t!("sel.copy_to", name = name),
                        "copy_to_peer",
                        labels,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.transfer_to_peer(false, cx);
                        }),
                        cx,
                    ))
                })
                .when(moves, |d| {
                    d.child(peer_button(
                        "sel-move-peer",
                        Icon::Cut,
                        t!("sel.move_to", name = name),
                        "move_to_peer",
                        labels,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.transfer_to_peer(true, cx);
                        }),
                        cx,
                    ))
                })
                .when(divider, |d| d.child(vertical_divider())),
        )
    }

    /// Where a drop on item `ix` goes, and whether the item itself is that target (drawn as
    /// one). A folder takes drops itself, and so does a zip, into it (#1490). A file inside a
    /// folder expanded in the list passes them to that folder, which is where it sits (#260):
    /// dropped on the folder's own file, a file stays put instead of moving up a level. Other
    /// files take none (the list's folder does). Among search results only a folder or a zip
    /// found takes them; nothing else there does.
    pub(in crate::explorer) fn drop_dir(&self, ix: usize) -> Option<(PathBuf, bool)> {
        if self.search.mode {
            let (path, is_dir) = self.path_at(ix)?;
            let dir = if is_dir { Some(path) } else { into_zip(&path) };
            return dir.map(|dir| (dir, true));
        }
        let model = self.model.as_ref()?;
        let entry = self.view()?.get(ix)?.clone();
        if entry.is_dir_like() {
            return Some((model.path.join(&*entry.name), true));
        }
        // By the name first: this is asked for each row drawn.
        if is_zip(&entry.name)
            && let Some(zip) = into_zip(&model.path.join(&*entry.name))
        {
            return Some((zip, true));
        }
        arke_core::tree::parent(&entry.name).map(|parent| (model.path.join(parent), false))
    }

    /// Item `ix` as a place to drop on, if it is a program, a shortcut or a script, which opens
    /// files dropped on it (#458, #1268) unless the shortcut leads to a folder (#1786); `None` for
    /// any other item. Among search results only a shortcut to a folder takes any.
    pub(super) fn drop_program(&self, ix: usize, cx: &Context<Self>) -> Option<DropPlace> {
        if self.search.mode {
            let (path, _) = self.path_at(ix).filter(|(_, is_dir)| !is_dir)?;
            return DropPlace::shortcut(&path, None, Self::drop_tab(cx));
        }
        let model = self.model.as_ref()?;
        let view = self.view()?;
        let entry = view.get(ix)?;
        let takes_files = super::super::dnd::runs_dropped_files(&entry.name)
            || crate::type_facts::TAKES_FILES.of(entry.extension());
        (!entry.is_dir_like() && takes_files)
            .then(|| DropPlace::program(model.path.join(&*entry.name), Self::drop_tab(cx)))
    }

    /// Total size of the selection: its files, and its folders whose size is known (see
    /// [`Self::selection_totals`]).
    pub(crate) fn selected_size(&self) -> Option<u64> {
        self.selection_totals()?.size
    }

    /// What the status row under the list says about the folder or the search: the item
    /// count and the like (`explorer/status_chip.rs`).
    pub(crate) fn info_parts(&self, cx: &App) -> Vec<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.search.global && !self.searches_tags() {
            return self.computer_info(cx);
        }
        if self.search.mode {
            if let Some(r) = &self.search.results {
                if self.shows_shelf() && self.nothing_to_search() {
                    return vec![tn!("info.items", r.matched as usize).into_owned()];
                }
                let mut s = tn!("info.matched", r.matched as usize).into_owned();
                if r.matched as usize > MAX_HITS {
                    s.push_str(&t!("info.showing_first", count = format_count(MAX_HITS)));
                }
                parts.push(s);
                if self.searches_tags() {
                    // Nothing was looked through for them but the contents of their files.
                    parts.extend(unread_info(r.unread));
                    parts.extend(missing_info(r.missing));
                    return parts;
                }
                let scanned = if r.contents {
                    tn!("info.content_read", r.read as usize).into_owned()
                } else {
                    t!("info.scanned", count = format_count(r.scanned as usize)).into_owned()
                };
                parts.push(if r.searching {
                    t!("info.searching", scanned = scanned).into_owned()
                } else {
                    scanned
                });
                if r.truncated {
                    parts.push(t!("info.truncated").into_owned());
                }
                if r.errors > 0 {
                    parts.push(tn!("info.unreadable", r.errors as usize).into_owned());
                }
                parts.extend(unread_info(r.unread));
            }
            return parts;
        }
        // Once the list says "Loading", the old folder's counts would read as the new one's.
        if let Some(model) = self.model.as_ref().filter(|_| !self.show_loading) {
            let total = format_count(model.entries.len());
            parts.push(if self.is_filtering() {
                let shown = self.view().map_or(0, |v| v.len());
                t!("info.filtered", shown = format_count(shown), total = total).into_owned()
            } else {
                tn!("info.items", model.entries.len()).into_owned()
            });
            if self.is_filtering() {
                parts.extend(self.content_info());
            }
            if self.hidden_count > 0 {
                let count = format_count(self.hidden_count);
                // The key the user gave "Show hidden items", not the default one; none, no hint.
                let shortcut =
                    crate::commands::key_now("toggle_hidden", cx).filter(|_| !self.compact_bar());
                parts.push(match shortcut {
                    Some(shortcut) => {
                        t!("info.hidden", count = count, shortcut = shortcut).into_owned()
                    }
                    None => t!("info.hidden_short", count = count).into_owned(),
                });
            }
            // Cached contents of a network folder: fresh data still loading or server unreachable.
            if self.showing_cached {
                parts.push(if self.error.is_some() {
                    t!("info.cached_offline").into_owned()
                } else {
                    t!("info.cached_refreshing").into_owned()
                });
            }
        }
        if self.pending.is_some() {
            // A folder slow to open says why instead, when its place knows (`held_up.rs`).
            parts.push(
                self.held_up_text()
                    .unwrap_or_else(|| t!("info.loading").into_owned()),
            );
        }
        parts
    }
}

/// The other pane's folder as Copy to/Move to name it.
fn peer_name(peer: &Path) -> String {
    arke_core::path::shown_name(peer)
}

/// "New folder" in the pane row: the same button with and without a selection.
fn new_folder_button(compact: bool, cx: &mut Context<Explorer>) -> AnyElement {
    action_button(
        "new-folder",
        Icon::FolderPlus,
        t!("ctx.new_folder"),
        Tone::Normal,
        compact,
        cx.listener(|this, _: &ClickEvent, w, cx| {
            this.new_folder(&NewFolder, w, cx);
        }),
    )
    .into_any_element()
}

/// The selection row's buttons, as [`hide_order`] lists them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    NewFolder,
    Open,
    Rename,
    Cut,
    Copy,
    MoveToPeer,
    CopyToPeer,
    Delete,
}

impl Act {
    /// The item it is in the user's arrangement (`layout.rs`): Copy to and Move to are one.
    const fn item(self) -> Item {
        match self {
            Self::NewFolder => Item::NewFolder,
            Self::Open => Item::Open,
            Self::Rename => Item::Rename,
            Self::Cut => Item::Cut,
            Self::Copy => Item::Copy,
            Self::MoveToPeer | Self::CopyToPeer => Item::Peer,
            Self::Delete => Item::Delete,
        }
    }

    /// It changes the folder the items are in.
    const fn changes(self) -> bool {
        match self {
            Self::NewFolder | Self::Rename | Self::Cut | Self::MoveToPeer | Self::Delete => true,
            Self::Open | Self::Copy | Self::CopyToPeer => false,
        }
    }

    /// A device that allows `allows` where the items are lets it be done (#737).
    const fn allowed_by(self, allows: Access) -> bool {
        match self {
            Self::NewFolder => allows.create,
            Self::Rename => allows.rename,
            Self::Cut | Self::MoveToPeer | Self::Delete => allows.delete,
            Self::Open | Self::Copy | Self::CopyToPeer => true,
        }
    }

    /// The regular button an item of the arrangement is; `None` for Copy to/Move to (drawn
    /// together) and Paste.
    const fn of(item: Item) -> Option<Self> {
        Some(match item {
            Item::NewFolder => Self::NewFolder,
            Item::Open => Self::Open,
            Item::Rename => Self::Rename,
            Item::Cut => Self::Cut,
            Item::Copy => Self::Copy,
            Item::Delete => Self::Delete,
            _ => return None,
        })
    }
}

/// The selection row's buttons in the order they move into "⋯" as the pane row narrows (#528):
/// New folder before any of the selection's (#2385), then the least used first: Open (Enter and a
/// double click do it), Rename (F2), Cut, Copy, and Delete last. In split view Copy to/Move to
/// the other side take the place of Open, Cut, Copy and Rename; Move to goes before Copy to, as
/// Cut goes before Copy.
const fn hide_order(peer: bool, count: usize) -> &'static [Act] {
    match (peer, count) {
        (true, _) => &[
            Act::NewFolder,
            Act::MoveToPeer,
            Act::CopyToPeer,
            Act::Delete,
        ],
        (false, 1) => &[
            Act::NewFolder,
            Act::Open,
            Act::Rename,
            Act::Cut,
            Act::Copy,
            Act::Delete,
        ],
        (false, _) => &[Act::NewFolder, Act::Open, Act::Cut, Act::Copy, Act::Delete],
    }
}

/// "⋯", for what the pane row has no room for (`id`: the selection's, or the view tools' with
/// nothing selected): it opens the selection's context menu under it, or the folder's, which
/// have them all (see [`Explorer::open_more_menu`]).
fn more_button(id: &'static str, cx: &mut Context<Explorer>) -> impl IntoElement + use<> {
    crate::components::IconButton::new(id, Icon::More, t!("sel.more"))
        .size(crate::components::IconButtonSize::Medium)
        .quiet()
        .into_div()
        .tooltip_below(t!("sel.more").to_string())
        // A screen reader's Enter and the keyboard in the pane row: opens where Shift+F10 would
        // (#322).
        .a11y_on_click(open_selection_menu(cx.entity().downgrade()))
        .toolbar_menu(id, open_selection_menu(cx.entity().downgrade()))
        // Opens on press, like the other menus.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.open_more_menu(event.position, window, cx);
            }),
        )
}

/// Opens "⋯"'s menu where Shift+F10 would: "⋯" pressed by a screen reader or from the keyboard.
fn open_selection_menu(
    this: gpui::WeakEntity<Explorer>,
) -> impl Fn(&mut Window, &mut App) + 'static {
    move |window, cx| {
        let size = window.viewport_size();
        let at = gpui::point(size.width / 2., size.height / 3.);
        let _ = this.update(cx, |this, cx| {
            this.open_more_menu(at, window, cx);
        });
    }
}

/// Records the width of the element it's drawn in into `slot`, drawing once more on the next
/// frame when it changed: a refresh while drawing is dropped (#528).
fn slot_probe(slot: &super::super::path_bar::SlotWidth) -> impl IntoElement + use<> {
    let slot = Rc::clone(slot);
    gpui::canvas(
        move |b, window, _| {
            if slot.replace(b.size.width) != b.size.width {
                crate::redraw::after_this_frame(window);
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Context bar action: icon plus label.
fn action_button(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    tone: Tone,
    compact: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    use crate::components::{Button, ButtonVariant, IconButton, IconButtonSize};
    // Destructive actions look like the others until pointed at (`ButtonVariant::QuietDanger`).
    let danger = tone == Tone::Danger;
    let label = SharedString::from(label.to_string());
    // At half width keep only the icon and move the label to the tooltip.
    let button = if compact {
        IconButton::new(id, icon, label.clone())
            .size(IconButtonSize::Medium)
            .quiet()
            .danger(danger)
            .into_div()
            .tooltip_below(label)
    } else {
        Button::new(id, label)
            .icon(icon)
            .variant(if danger {
                ButtonVariant::QuietDanger
            } else {
                ButtonVariant::Quiet
            })
            .into_div()
    };
    button.toolbar_button(id, on_click)
}

/// Toggle the side preview pane (setting shared by all tabs).
fn preview_button(on: bool, cx: &mut Context<Explorer>) -> impl IntoElement + use<> {
    use crate::settings::SettingsStore;
    // Names the key of Quick Look as it is now; with none, only the pane.
    let tip = match crate::commands::key_now("quick_look", cx) {
        Some(shortcut) => t!("ctx.preview", shortcut = shortcut).into_owned(),
        None => t!("settings.preview").into_owned(),
    };
    crate::components::Toggle::new("toggle-preview", Icon::Preview, tip.clone(), on)
        .into_div()
        .toolbar_button(
            "toggle-preview",
            cx.listener(move |_, _: &ClickEvent, _, cx| {
                SettingsStore::global(cx)
                    .update(cx, |s, cx| s.update(|st| st.preview_pane = !on, cx));
            }),
        )
        .tooltip_below(tip)
}

/// Split / unsplit. Folders let go on it open side by side (`place`).
fn split_button(
    split: bool,
    place: DropPlace,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let label = if split {
        t!("ctx.split_off")
    } else {
        t!("ctx.split_on")
    };
    let tip = crate::commands::with_key(&label, "toggle_split", cx);
    crate::components::Toggle::new(
        // Different ids per state so the old tooltip ("Split into two panes") doesn't linger
        // after the click.
        if split { "toggle-split-off" } else { "toggle-split" },
        Icon::Split,
        label,
        split,
    )
    .into_div()
    // One id in both states, so the keyboard stays on it.
    .toolbar_button("toggle-split", on_click)
    .drop_target(place)
    .tooltip_below(tip)
}

/// Split view "Copy to/Move to the other side": thin accent outline naming the destination.
fn peer_button(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    command: &'static str,
    show_label: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let tip = crate::commands::with_key(&label, command, cx);
    let key = crate::commands::key_now(command, cx);
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .h(theme::h_ctl_sm())
        .px(theme::s_8())
        .flex()
        // Truncate the folder name when space is short so the button isn't squeezed out.
        .when(show_label, |d| d.flex_shrink(1.).min_w(theme::s_32()))
        .when(!show_label, gpui::Styled::flex_none)
        .items_center()
        .gap(theme::s_6())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::signal_line())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .text_color(theme::text())
        .hover(|s| s.bg(theme::signal_wash()))
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon())
                .flex_none()
                .text_color(theme::signal()),
        )
        .when(show_label, |d| {
            d.child(div().min_w_0().truncate().child(label.to_string()))
        })
        .a11y_lazy(gpui::Role::Button, || label.to_string())
        .when_some(key, gpui::StatefulInteractiveElement::aria_keyshortcuts)
        .tooltip_below(tip)
        .toolbar_button(id, on_click)
}
