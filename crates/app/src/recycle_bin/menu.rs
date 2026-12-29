// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The menu of the Recycle Bin's items: which rows it has and what they do. The rest (its window,
//! keys, access keys and what a screen reader is told) is the file list's own menu, which the list
//! of the page's tab opens ([`PageMenu`]).

use std::rc::Rc;

use gpui::{App, Context, Entity, Pixels, Point, SharedString, WeakEntity, Window, point, px};

use super::RecycleBin;
use crate::assets::Icon;
use crate::explorer::{Explorer, MenuCommand, PageMenu, SideRow, TypedList as _, assign_access};

/// A row of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuPick {
    Restore,
    /// Open the original location (one item selected)
    Origin,
    /// Cut, to paste them into a folder (#739)
    Cut,
    Purge,
}

impl MenuPick {
    fn label(self) -> SharedString {
        match self {
            Self::Restore => t!("recycle.restore"),
            Self::Origin => t!("recycle.open_from"),
            Self::Cut => t!("menu.cut"),
            Self::Purge => t!("recycle.purge"),
        }
        .into_owned()
        .into()
    }

    /// The `access.*` name of the row's access key: Delete permanently has the key a folder's
    /// Delete has (#844).
    const fn access_name(self) -> &'static str {
        match self {
            Self::Restore => "restore",
            Self::Origin => "open_from",
            Self::Cut => "recycle_cut",
            Self::Purge => "purge",
        }
    }

    const fn icon(self) -> Icon {
        match self {
            Self::Restore => Icon::Restore,
            Self::Origin => Icon::Open,
            Self::Cut => Icon::Cut,
            Self::Purge => Icon::Trash,
        }
    }
}

impl RecycleBin {
    /// The list of the page's tab, which draws the menu.
    pub(crate) fn menu_list(&self) -> Option<Entity<Explorer>> {
        self.runner.as_ref().and_then(WeakEntity::upgrade)
    }

    /// Whether the items' menu is open.
    pub(super) fn menu_open(&self, cx: &App) -> bool {
        self.menu_list()
            .is_some_and(|list| list.read(cx).page_menu_open())
    }

    /// The page is gone: its menu closes with it.
    pub(super) fn take_menu_along(&mut self, cx: &mut App) {
        if self.menu_open(cx)
            && let Some(list) = self.menu_list()
        {
            list.update(cx, Explorer::drop_page_menu);
        }
    }

    /// The menu's rows, for what is selected.
    fn menu_picks(&self) -> Vec<MenuPick> {
        let one = self.selection.len() == 1;
        let mut picks = vec![MenuPick::Restore];
        picks.extend(one.then_some(MenuPick::Origin));
        picks.extend([MenuPick::Cut, MenuPick::Purge]);
        picks
    }

    /// Opens the menu of what is selected at `position`. `by_key`: with the keyboard.
    pub(super) fn open_menu(
        &mut self,
        position: Point<Pixels>,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.is_empty() || self.ask.is_some() || Self::busy(cx).is_some() {
            return;
        }
        let Some(list) = self.menu_list() else {
            return;
        };
        self.notice = None;
        let picks = self.menu_picks();
        let labels: Vec<SharedString> = picks.iter().map(|pick| pick.label()).collect();
        let named: Vec<(Option<&'static str>, &str)> = picks
            .iter()
            .zip(&labels)
            .map(|(pick, label)| (Some(pick.access_name()), &**label))
            .collect();
        let access = assign_access(&named);
        let rows = picks
            .iter()
            .enumerate()
            .zip(labels.iter().zip(access))
            .map(|((ix, pick), (label, access))| SideRow {
                label: label.clone(),
                command: MenuCommand::Side(ix, None),
                access,
                icon: Some(pick.icon()),
                checked: false,
                danger: *pick == MenuPick::Purge,
                line_before: *pick == MenuPick::Purge,
                shortcut: None,
                children: Vec::new(),
            })
            .collect();
        let page = cx.weak_entity();
        let run = move |command, _: &mut Window, cx: &mut App| {
            if let MenuCommand::Side(ix, _) = command
                && let Some(&pick) = picks.get(ix)
            {
                let _ = page.update(cx, |this, cx| this.run_pick(pick, cx));
            }
        };
        let menu = PageMenu {
            rows,
            run: Rc::new(run),
            by_key,
            position,
            back: self.focus.clone(),
        };
        list.update(cx, |list, cx| list.open_page_menu(menu, window, cx));
        cx.notify();
    }

    /// Shift+F10 or the menu key: the menu of the item the cursor is on (it alone, unless it is
    /// selected too), beside its row.
    pub(super) fn menu_from_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask.is_some() {
            return;
        }
        let Some(row) = self.menu_target() else {
            return;
        };
        let at = self
            .typing()
            .cursor_bounds()
            .filter(|_| self.cursor == Some(row))
            .map_or_else(
                || point(px(48.), px(96.)),
                |row| point(row.left() + px(24.), row.bottom()),
            );
        self.select_for_menu(row);
        self.open_menu(at, true, window, cx);
    }

    fn run_pick(&mut self, pick: MenuPick, cx: &mut Context<Self>) {
        match pick {
            MenuPick::Restore => self.restore_chosen(cx),
            MenuPick::Cut => self.cut_chosen(cx),
            MenuPick::Origin => self.open_origin(cx),
            MenuPick::Purge => self.ask_purge_chosen(cx),
        }
    }
}
