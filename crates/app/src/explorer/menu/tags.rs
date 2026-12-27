// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Tags" (#312): the submenu that puts tags on the items the menu is for, or takes them off.
//!
//! - One row in the menu, with the bookmarks they all have at its right. The submenu lists the
//!   tags, those with a check; a click changes one and the menu stays, for the next.
//! - A box above them finds a tag or makes one, as in the list in the corner of the pane
//!   (`tagging/list.rs`). A menu's windows never take the keyboard, so what is typed goes to a
//!   text box in the menu's own window, there under the submenu but not to be seen
//!   ([`Explorer::render_menu_tag_input`]), which gives input methods their place too; the box in
//!   the submenu shows what is in it.

use std::path::PathBuf;
use std::rc::Rc;

use arke_core::tags::{TagColor, TagId, clean_name, next_color, same_name};
use gpui::{
    AnyElement, App, Context, Entity, Focusable as _, Pixels, Point, SharedString, Subscription,
    Window, anchored, deferred, div, prelude::*, px,
};
use rust_i18n::t;

use super::access::own_access;
use super::{
    ContextMenu, MenuCommand, MenuConfirm, MenuDismiss, MenuEntry, MenuItem, MenuLeft, item, lab,
    placeholder, text_row,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::explorer::ops::UndoHistory;
use crate::explorer::tagging::{OnPick, Pick, color_row};
use crate::explorer::view::tag_marks::tag_mark;
use crate::settings::SettingsStore;
use crate::tags::TagStore;
use crate::text_input::{self, InputEvent, TextInput};
use crate::theme;

/// The submenu's key (`MenuEntry::Submenu::key`), its entry in Settings › Context menu.
pub(super) const TAGS: &str = "tags";

/// Rows shown at once; the half one says there is more.
const ROWS: f32 = 8.5;

/// How many bookmarks the row in the menu shows.
const SHOWN: usize = 3;

/// What an open menu has for its "Tags".
#[derive(Default)]
pub(super) struct TagMenu {
    /// The box typed into, made when the submenu first opens.
    find: Option<(Entity<TextInput>, [Subscription; 2])>,
    /// The tags all the menu's items have, and their colors.
    has: Vec<TagId>,
    colors: Vec<TagColor>,
    /// The color picked for the tag about to be made, and whether the strip of hues is shown.
    color: Option<TagColor>,
    hues: bool,
    /// Where the submenu is drawn, in the menu's own window.
    corner: Option<Point<Pixels>>,
}

impl TagMenu {
    fn typed(&self, cx: &App) -> String {
        self.find
            .as_ref()
            .map_or_else(String::new, |(find, _)| find.read(cx).query_text())
    }

    /// Reads what all of `targets` have.
    fn read(&mut self, targets: &[(PathBuf, bool)], cx: &App) {
        self.has = shared(targets, cx);
        let known = crate::tags::tags(cx);
        self.colors = known
            .iter()
            .filter(|tag| self.has.contains(&tag.id))
            .map(|tag| tag.color)
            .collect();
    }

    /// The submenu's rows for what is typed.
    fn rows(&self, cx: &App) -> Vec<MenuEntry> {
        let (tags, make) = crate::tags::find(&self.typed(cx), cx);
        let mut rows: Vec<MenuEntry> = tags
            .into_iter()
            .map(|tag| {
                MenuEntry::Item(MenuItem {
                    checked: self.has.contains(&tag.id),
                    tag: Some(tag.color),
                    ..text_row(tag.name.into(), None, MenuCommand::ToggleTag(tag.id), true)
                })
            })
            .collect();
        if let Some(name) = make {
            let label = t!("tag.make", name = name);
            rows.push(MenuEntry::Item(MenuItem {
                tag: Some(self.new_color(cx)),
                ..text_row(label.into(), None, MenuCommand::MakeTag, true)
            }));
        }
        if rows.is_empty() {
            rows.push(placeholder(t!("tag.empty")));
        }
        rows
    }

    fn new_color(&self, cx: &App) -> TagColor {
        self.color
            .unwrap_or_else(|| next_color(&crate::tags::tags(cx)))
    }
}

/// The tags every one of `targets` has.
fn shared(targets: &[(PathBuf, bool)], cx: &App) -> Vec<TagId> {
    let (Some(store), Some(((first, _), others))) =
        (TagStore::try_global(cx), targets.split_first())
    else {
        return Vec::new();
    };
    let items = store.read(cx).items();
    let mut all = items.of(&arke_core::path::key(first)).to_vec();
    for (path, _) in others {
        if all.is_empty() {
            break;
        }
        let has = items.of(&arke_core::path::key(path));
        all.retain(|tag| has.contains(tag));
    }
    all
}

/// The submenu with `children`; greyed where the items can't have tags.
pub(super) fn tags_submenu(children: Vec<MenuEntry>, enabled: bool) -> MenuEntry {
    let label = t!("tag.list");
    let access = own_access(TAGS, &label, None);
    MenuEntry::Submenu {
        label: label.into(),
        access,
        enabled,
        icon: None,
        glyph: Some(Icon::Tag),
        children,
        shell: false,
        lazy: None,
        key: Some(TAGS),
        pin: None,
    }
}

/// Puts the submenu for `targets` into `entries`, above the shelf's row ("Add to shelf"); what it
/// needs to know of them is returned, for the menu to keep. Nothing with tags turned off.
pub(super) fn add_tags_row(
    entries: &mut Vec<MenuEntry>,
    targets: &[(PathBuf, bool)],
    cx: &App,
) -> TagMenu {
    let mut tags = TagMenu::default();
    let Some((first, _)) = targets.first().filter(|_| crate::tags::on(cx)) else {
        return tags;
    };
    tags.read(targets, cx);
    let row = tags_submenu(tags.rows(cx), crate::tags::can_tag(first));
    let shelf = entries.iter().position(|entry| {
        matches!(entry, MenuEntry::Item(item)
            if matches!(item.command, MenuCommand::AddToShelf | MenuCommand::TakeOffShelf))
    });
    entries.insert(shelf.unwrap_or(entries.len()), row);
    tags
}

/// Whether `entry` is the submenu.
pub(super) fn is_tags(entry: &MenuEntry) -> bool {
    matches!(
        entry,
        MenuEntry::Submenu {
            key: Some(TAGS),
            ..
        }
    )
}

impl ContextMenu {
    /// The level the tags are listed at, while they are; the row that opens it is one before.
    pub(super) fn tag_level(&self) -> Option<usize> {
        let last = self.open.len().checked_sub(1)?;
        let row = self.level(last).get(self.open[last])?;
        is_tags(row).then_some(last + 1)
    }

    /// The colors at the right of the row in the menu, and how many more there are.
    pub(super) fn tag_colors(&self) -> impl IntoElement + use<> {
        let left = self.tags.colors.len().saturating_sub(SHOWN);
        let marks = self.tags.colors.iter().take(SHOWN);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .text_size(theme::fs_11())
            .text_color(theme::text_muted())
            .children(marks.map(|color| tag_mark(*color, theme::scaled_px(8.))))
            .when(left > 0, |d| d.child(format!("+{left}")))
    }

    /// Lists the tags again, for what is typed and what the items have now.
    fn list_tags(&mut self, cx: &App) {
        let Some(level) = self.tag_level() else {
            return;
        };
        let rows = self.tags.rows(cx);
        if let Some(children) = self.level_mut(level) {
            *children = rows;
        }
    }

    /// The row Enter takes with something typed: the tag called just that, or the one that makes
    /// it.
    fn highlight_typed(&mut self, cx: &App) {
        let Some(level) = self.tag_level() else {
            return;
        };
        let typed = clean_name(&self.tags.typed(cx));
        let known = crate::tags::tags(cx);
        let named = known.iter().find(|tag| same_name(&tag.name, &typed));
        let wanted = named.map_or(MenuCommand::MakeTag, |tag| MenuCommand::ToggleTag(tag.id));
        self.highlighted = self.row_of(level, wanted);
        if let Some(ix) = self.highlighted {
            self.scroll_row_into_view(level, ix);
        }
    }

    fn row_of(&self, level: usize, command: MenuCommand) -> Option<usize> {
        let is = |entry: &MenuEntry| matches!(entry, MenuEntry::Item(i) if i.command == command);
        self.level(level).iter().position(is)
    }

    /// What a screen reader is told of the row the keys are on, while the box has the focus.
    fn tag_row_words(&self) -> Option<String> {
        let row = self.level(self.open.len()).get(self.highlighted?)?;
        let MenuEntry::Item(item) = row else {
            return None;
        };
        Some(if item.checked {
            format!("{}, {}", item.label, t!("tag.has"))
        } else {
            item.label.to_string()
        })
    }
}

impl Explorer {
    /// Before each render: while the tags are listed the keyboard is in their box, and it goes
    /// back to the menu with them.
    pub(in crate::explorer) fn sync_menu_tags(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.open.as_ref() else {
            return;
        };
        if let Some(level) = menu.tag_level() {
            let popup = menu.popups.get(level);
            let corner = popup.and_then(|popup| popup.state.corner_in(window));
            let held = menu.focus.is_focused(window);
            let find = self.menu_tag_box(window, cx);
            if let Some(menu) = self.context_menu.open.as_mut() {
                menu.tags.corner = corner.or(menu.tags.corner);
            }
            if held {
                let find = find.focus_handle(cx);
                window.focus(&find, cx);
            }
            return;
        }
        let Some((find, _)) = &menu.tags.find else {
            return;
        };
        let find = find.clone();
        if find.focus_handle(cx).is_focused(window) {
            window.focus(&menu.focus, cx);
        }
        if !find.read(cx).text().is_empty() {
            find.update(cx, |find, cx| find.set_text("", cx));
            self.refill_tags(cx);
        }
    }

    /// The submenu closed with something typed: the next time it lists all the tags again.
    fn refill_tags(&mut self, cx: &App) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let rows = menu.tags.rows(cx);
        if let Some(MenuEntry::Submenu { children, .. }) =
            super::submenus::main_rows_mut(&mut menu.entries).find(|entry| is_tags(entry))
        {
            *children = rows;
        }
    }

    fn menu_tag_box(&mut self, window: &Window, cx: &mut Context<Self>) -> Entity<TextInput> {
        let made = self.context_menu.open.as_ref().and_then(|menu| {
            let (find, _) = menu.tags.find.as_ref()?;
            Some(find.clone())
        });
        if let Some(find) = made {
            return find;
        }
        let find = cx.new(|cx| TextInput::new(t!("tag.find"), cx));
        let heard = cx.subscribe_in(&find, window, Self::on_menu_tag_input);
        // The box in the submenu shows its caret too.
        let drawn = cx.observe(&find, |_, _, cx| cx.notify());
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.tags.find = Some((find.clone(), [heard, drawn]));
        }
        find
    }

    fn on_menu_tag_input(
        &mut self,
        find: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {
                if let Some(menu) = self.context_menu.open.as_mut() {
                    menu.list_tags(cx);
                    menu.highlighted = None;
                    if !clean_name(&menu.tags.typed(cx)).is_empty() {
                        menu.highlight_typed(cx);
                    }
                }
                cx.notify();
            }
            InputEvent::Confirm => self.menu_confirm(&MenuConfirm, window, cx),
            // What was typed goes first, then the submenu.
            InputEvent::Cancel if !find.read(cx).text().is_empty() => {
                find.update(cx, |find, cx| find.set_text("", cx));
                if let Some(menu) = self.context_menu.open.as_mut() {
                    menu.list_tags(cx);
                    menu.highlighted = None;
                }
                cx.notify();
            }
            InputEvent::Cancel => self.menu_dismiss(&MenuDismiss, window, cx),
        }
    }

    /// The box has the keyboard: a letter is typed, and is no row's access key.
    pub(super) fn menu_tags_typing(&self, window: &Window, cx: &App) -> bool {
        self.context_menu.open.as_ref().is_some_and(|menu| {
            let find = menu.tags.find.as_ref();
            find.is_some_and(|(find, _)| find.focus_handle(cx).is_focused(window))
        })
    }

    /// Changes the tag of `command` on the menu's items, making it first if it is a new one. The
    /// menu stays open. `false` for any other command.
    pub(super) fn run_tag_row(&mut self, command: MenuCommand, cx: &mut Context<Self>) -> bool {
        if !matches!(command, MenuCommand::ToggleTag(_) | MenuCommand::MakeTag) {
            return false;
        }
        let Some(menu) = self.context_menu.open.as_mut() else {
            return true;
        };
        let store = TagStore::global(cx);
        let (tag, on) = if let MenuCommand::ToggleTag(tag) = command {
            (tag, !menu.tags.has.contains(&tag))
        } else {
            let (name, color) = (menu.tags.typed(cx), menu.tags.color.take());
            menu.tags.hues = false;
            let Some(tag) = store.update(cx, |store, cx| store.make_tag(&name, color, cx)) else {
                return true;
            };
            (tag, true)
        };
        let paths: Vec<PathBuf> = menu.targets.iter().map(|(path, _)| path.clone()).collect();
        let undo = store.update(cx, |store, cx| store.set(&paths, tag, on, cx));
        if let Some((find, _)) = &menu.tags.find {
            find.update(cx, |find, cx| find.set_text("", cx));
        }
        menu.tags.read(&menu.targets, cx);
        menu.list_tags(cx);
        if let Some(level) = menu.tag_level() {
            menu.highlighted = menu.row_of(level, MenuCommand::ToggleTag(tag));
            if let Some(ix) = menu.highlighted {
                menu.scroll_row_into_view(level, ix);
            }
        }
        if let Some(undo) = undo {
            UndoHistory::push_tags(cx, undo, true);
        }
        cx.notify();
        true
    }

    /// The text box typed into while the tags are listed: in the menu's own window, where the
    /// submenu is but never seen, so an input method opens its window beside the box shown there.
    pub(super) fn render_menu_tag_input(
        menu: &ContextMenu,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        menu.tag_level()?;
        let (find, _) = menu.tags.find.as_ref()?;
        let at = menu.tags.corner.unwrap_or(menu.position);
        Some(
            div()
                .id("menu-tag-input")
                .a11y_announce(|| menu.tag_row_words())
                // Left has nowhere to go in an empty box: it leaves the submenu, as elsewhere.
                .capture_action(cx.listener(|this, _: &text_input::Left, window, cx| {
                    let menu = this.context_menu.open.as_ref();
                    if menu.is_some_and(|menu| menu.tags.typed(cx).is_empty()) {
                        cx.stop_propagation();
                        this.menu_left(&MenuLeft, window, cx);
                    }
                }))
                .child(deferred(
                    anchored().position(at).child(
                        div()
                            .opacity(0.)
                            .w(width())
                            .h(theme::h_ctl_md())
                            .flex()
                            .px(theme::s_16())
                            .child(find.clone()),
                    ),
                ))
                .into_any_element(),
        )
    }

    /// The box as the submenu shows it, above the tags.
    pub(super) fn render_menu_tag_box(menu: &ContextMenu, cx: &App) -> AnyElement {
        let find = menu.tags.find.as_ref().map(|(find, _)| find.read(cx));
        let text = find.map_or("", TextInput::text);
        let caret = find.map_or(0, |find| find.selection().end).min(text.len());
        let bar = div()
            .flex_none()
            .w(px(1.))
            .h(theme::s_16())
            .bg(theme::text());
        let part = |text: &str| div().flex_none().child(SharedString::from(text.to_owned()));
        let shown = if text.is_empty() {
            div()
                .child(bar)
                .child(part(&t!("tag.find")).text_color(theme::text_subtle()))
        } else {
            let (before, after) = text.split_at(caret);
            div().child(part(before)).child(bar).child(part(after))
        };
        crate::components::field_frame(true)
            .debug_selector(|| "menu-tag-box".to_owned())
            .h(theme::h_ctl_md())
            .mx(theme::s_8())
            .mb(theme::s_4())
            .child(
                shown
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap(),
            )
            .into_any_element()
    }

    /// The colors for the tag about to be made, below the rows.
    pub(super) fn render_menu_tag_colors(
        menu: &ContextMenu,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        menu.row_of(menu.tag_level()?, MenuCommand::MakeTag)?;
        let this = cx.entity().downgrade();
        let pick: OnPick = Rc::new(move |pick, _, cx| {
            let _ = this.update(cx, |this, cx| {
                if let Some(menu) = this.context_menu.open.as_mut() {
                    match pick {
                        Pick::Color(color) => menu.tags.color = Some(color),
                        Pick::Hues => menu.tags.hues = !menu.tags.hues,
                    }
                    menu.list_tags(cx);
                }
                cx.notify();
            });
        });
        let color = menu.tags.new_color(cx);
        Some(
            div()
                .px(theme::s_16())
                .pt(theme::s_4())
                .pb(theme::s_4())
                .child(color_row(color, menu.tags.hues, None, window, &pick))
                .into_any_element(),
        )
    }
}

/// Tags on and off, where the list of them is: in the status row's menu.
impl Explorer {
    /// Right-click on the status row.
    pub(in crate::explorer) fn open_status_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = if crate::tags::on(cx) {
            let label = lab("tags_off", t!("tag.turn_off"));
            item(label, None, MenuCommand::TurnTags(false))
        } else {
            let label = lab("tags_on", t!("tag.turn_on"));
            item(label, None, MenuCommand::TurnTags(true))
        };
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.release_shell_menu();
        let menu = ContextMenu::new(position, vec![row], focus, Vec::new(), Some(&**cx));
        self.show_menu(menu, window, cx);
    }

    pub(super) fn turn_tags(&mut self, on: bool, cx: &mut Context<Self>) {
        // What was being tagged item after item is done.
        self.stop_sticking(cx);
        set_tags_on(on, cx);
        self.notice.undo = None;
        self.notice.text = None;
        if !on {
            // Where to find it again, said as it goes.
            let text = t!("tag.turned_off").into_owned();
            self.notice.text = Some(text.clone());
            self.notice.actions = vec![crate::explorer::NoticeAction {
                text,
                label: t!("toast.undo").into_owned().into(),
                run: Rc::new(|cx| set_tags_on(true, cx)),
            }];
        }
        cx.notify();
    }
}

fn set_tags_on(on: bool, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|settings| settings.tags_on = on, cx);
    });
}

/// How wide the submenu is, whatever is typed.
pub(super) fn width() -> Pixels {
    theme::width_for_text(236.)
}

/// How high its rows get before they scroll.
pub(super) fn rows_height() -> Pixels {
    (theme::h_ctl_sm() + theme::s_4()) * ROWS
}
