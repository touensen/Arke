// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drawing an open menu: the element in the menu's own window that keeps its keys, one popup
//! window per level, and the rows, buttons and pins of a level.

use std::rc::Rc;

use arke_core::tags::TagColor;
use gpui::{
    AnimationExt, AnyElement, AnyWindowHandle, App, ClickEvent, Context, ElementId, HighlightStyle,
    InteractiveElement, IntoElement, MouseDownEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, StyledText, UnderlineStyle, WeakEntity, Window, canvas,
    div, img, prelude::FluentBuilder, px, svg,
};

use super::access::{Cues, button_key, button_text_access, click_command, drawn_text};
use super::{ContextMenu, LEVEL_STRIDE, LevelPopup, MenuCommand, MenuEntry, MenuItem};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::explorer::view::tag_marks::tag_mark;
use crate::media::MenuIcon;
use crate::settings::SettingsStore;
use crate::shell::Access;
use crate::theme::{self, UiFont as _};

/// A row's text with its access key underlined, when the underlines are shown. The CJK form
/// writes the key after the text, as `(O)`, which is there whether underlined or not.
pub(crate) fn access_text(label: SharedString, access: Option<Access>, cues: Cues) -> AnyElement {
    let Some(access) = access else {
        return label.into_any_element();
    };
    if hides_trailing_key(access, cues, &rust_i18n::locale()) {
        return label.into_any_element();
    }
    let (text, at) = drawn_text(label, access);
    let end = at + access.key.len_utf8();
    if !cues.shown() || text.get(at..end).is_none() {
        return text.into_any_element();
    }
    let underline = HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: None,
            wavy: false,
        }),
        ..HighlightStyle::default()
    };
    StyledText::new(text)
        .with_highlights([(at..end, underline)])
        .into_any_element()
}

/// The widest a menu gets, whatever its rows say.
pub(crate) fn widest() -> Pixels {
    crate::theme::width_for_text(420.)
}

/// The room at each side of an icon button's label, and at each end of their row inside its margin:
/// at the menu's edges a label has what the other rows' text has, and never touches the edge. The
/// buttons share the row evenly while the labels fit; when they don't, they take what they need,
/// and the menu is as wide as that.
pub(crate) fn action_room() -> Pixels {
    theme::s_4()
}

/// How many buttons the icon row takes on its one line (#2350): as many icons as the narrowest menu
/// has room for with the room a row has beside its own, so that they fit whatever the other rows
/// say, and in every language.
pub(crate) fn icon_row_holds() -> usize {
    let row = theme::menu_min_w() - (theme::s_4() + action_room()) * 2.;
    let button = theme::icon() + theme::s_8() * 2.;
    ((row + theme::s_2()) / (button + theme::s_2())).floor() as usize
}

/// The label `label` of one of `count` icon buttons, drawn as `text`; their labels have `letters`
/// in all. The buttons must still fit in the widest menu, so each label has the share of the room
/// its length is of them all, and ends in an ellipsis past that: only in a very wide font.
pub(crate) fn action_label(
    text: AnyElement,
    label: &str,
    letters: usize,
    count: usize,
) -> gpui::Div {
    // Each label's room, and the row's margin and room at its ends.
    let rooms = action_room() * 2. * count as f32 + (theme::s_4() + action_room()) * 2.;
    let gaps = theme::s_2() * count.saturating_sub(1) as f32;
    let share = label.chars().count() as f32 / letters.max(1) as f32;
    div()
        .max_w((widest() - rooms - gaps) * share)
        .truncate()
        .child(text)
}

/// The `name` of button `ix` of the icon row's `count`, which have none under them (#2350), while
/// the keyboard is on it: over the rows beside the icon row, as a tooltip is, so nothing moves. It
/// is as far along the row as its button, so it never leaves the menu.
pub(crate) fn action_name(
    name: &SharedString,
    (ix, count): (usize, usize),
    on_top: bool,
) -> gpui::Deferred {
    let before = (ix * 2 + 1) as f32;
    let after = (count * 2) as f32 - before;
    gpui::deferred(
        div()
            .debug_selector(|| "menu-action-name".to_owned())
            .absolute()
            .left_0()
            .right_0()
            .map(|d| {
                if on_top {
                    d.top(gpui::relative(1.))
                } else {
                    d.bottom(gpui::relative(1.))
                }
            })
            .flex()
            .child(div().flex_basis(px(0.)).flex_grow(before))
            .child(crate::workspace::tooltip_text(name))
            .child(div().flex_basis(px(0.)).flex_grow(after)),
    )
}

/// Whether a row keeps its plain words, without its key: outside Windows, a key that isn't a
/// letter of a Western label (File Explorer's X after "Show in File Manager") trails it as `(X)`
/// only once the keys are shown, so a menu opened with the mouse keeps the plain words, as no
/// file manager there writes keys after them. Chinese, Japanese and Korean write every key that
/// way and keep it.
fn hides_trailing_key(access: Access, cues: Cues, locale: &str) -> bool {
    cfg!(not(windows))
        && access.at.is_none()
        && !cues.shown()
        && !super::access::writes_key_after(locale)
}

/// [`button_key`] drawn as a small muted letter beside the top of the icon button's icon, like a
/// superscript, with no box. It is laid over the button, so the button keeps its size and nothing
/// moves when it comes and goes. Its place is set against the icon (a box the icon's size): the
/// gap after it plus the widest letter (about 10 px) fit in the space beside the icon even in the
/// narrowest button, about 36 px with six in a 240 px menu, and the space before the next one's.
fn key_badge(key: char, enabled: bool, command: MenuCommand) -> AnyElement {
    div()
        .debug_selector(move || format!("menu-action-key-{command:?}"))
        .absolute()
        .top(-theme::s_2())
        .left(theme::icon() + theme::s_4())
        .text_size(theme::fs_11())
        .line_height(gpui::relative(theme::LH_TIGHT))
        .text_color(if enabled {
            theme::text_muted()
        } else {
            theme::text_disabled()
        })
        .child(key.to_string())
        .into_any_element()
}

impl Explorer {
    /// While a menu is open, what stays in its own window: its keys and focus, and closing on a
    /// press anywhere in the window. Its levels are drawn in windows of their own
    /// (`render_menu_popup`), opened from here as levels open. The menu of a place outside the
    /// list or of a page's items, and a submenu of one of the window's own menus, are drawn by the
    /// window instead (`render_window_menu`, `render_side_menu`).
    pub(in crate::explorer) fn render_context_menu(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let side = (self.context_menu.open.as_ref())
            .is_some_and(|menu| menu.side.is_some() || menu.run_by.is_outside());
        (!side).then(|| self.render_menu_keys(cx)).flatten()
    }

    /// What the open menu of a place outside the list (`open_place_menu`) or of a page's items
    /// (`open_page_menu`) keeps in the window, drawn by the window: this pane may be under a page.
    pub(crate) fn render_window_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.window_menu_open()
            .then(|| self.render_menu_keys(cx))
            .flatten()
    }

    /// Whether a menu the window draws is open here.
    pub(crate) fn window_menu_open(&self) -> bool {
        (self.context_menu.open.as_ref()).is_some_and(|menu| menu.run_by.is_outside())
    }

    /// The open menu's element in its window: its keys, focus and rows for a screen reader.
    pub(super) fn render_menu_keys(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.sync_menu_popups(cx);
        let menu = self.context_menu.open.as_ref()?;
        Some(
            div()
                .id("context-menu-keys")
                .role(gpui::Role::Menu)
                .aria_label(menu_a11y_label(menu))
                .children(menu_a11y_items(menu))
                .absolute()
                .size_0()
                .key_context("ContextMenu")
                .track_focus(&menu.focus)
                .on_action(cx.listener(Self::menu_up))
                .on_action(cx.listener(Self::menu_down))
                .on_action(cx.listener(Self::menu_home))
                .on_action(cx.listener(Self::menu_end))
                .on_action(cx.listener(Self::menu_left))
                .on_action(cx.listener(Self::menu_right))
                .on_action(cx.listener(Self::menu_confirm))
                .on_action(cx.listener(Self::menu_dismiss))
                .on_key_down(cx.listener(Self::menu_key))
                .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    log::info!("menu closes: {:?} button pressed in its window", e.button);
                    this.close_menu(window, cx);
                }))
                .children(Self::render_menu_tag_input(menu, cx))
                .into_any_element(),
        )
    }

    /// Opens the windows of the levels that aren't open yet. The windows of levels closed since
    /// close themselves: their content is gone (`render_menu_popup`).
    fn sync_menu_popups(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let open = &menu.open;
        let still = menu
            .popups
            .iter()
            .enumerate()
            .take_while(|(level, popup)| *level <= open.len() && popup.path[..] == open[..*level])
            .count();
        menu.popups.truncate(still);
        if menu.popups.len() > menu.open.len() || menu.opening || menu.popup_failed {
            return;
        }
        menu.opening = true;
        let this = cx.weak_entity();
        // Not now: a popup draws its level as it opens, which reads this view.
        App::defer(cx, move |cx| Self::open_menu_popups(&this, cx));
    }

    /// Opens the missing levels' windows, outer first: a submenu is placed beside its row in the
    /// window of the level before it.
    fn open_menu_popups(this: &WeakEntity<Self>, cx: &mut App) {
        while let Ok(Some((serial, path, owner, anchor, group))) =
            this.update(cx, |this, _| this.next_menu_popup())
        {
            let content: crate::popup::Content = {
                let (this, path) = (this.clone(), path.clone());
                Rc::new(move |max_h, window, cx| {
                    this.update(cx, |this, cx| {
                        this.render_menu_popup(serial, &path, max_h, window, cx)
                    })
                    .ok()
                    .flatten()
                })
            };
            let dismiss: crate::popup::Dismiss = {
                let this = this.clone();
                Rc::new(move |cx| {
                    log::info!("menu closes: a press beside its panel");
                    let _ = owner.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.close_menu(window, cx))
                    });
                })
            };
            let state = crate::popup::open(owner, anchor, &group, content, dismiss, true, cx);
            let kept = this
                .update(cx, |this, _| this.keep_menu_popup(serial, path, state))
                .unwrap_or(false);
            if !kept {
                break;
            }
        }
        let _ = this.update(cx, |this, _| {
            if let Some(menu) = this.context_menu.open.as_mut() {
                menu.opening = false;
            }
        });
    }

    /// The next level to open a window for: its menu, path, owner window, place and group.
    fn next_menu_popup(
        &self,
    ) -> Option<(
        u64,
        Vec<usize>,
        AnyWindowHandle,
        crate::popup::Anchor,
        crate::popup::Group,
    )> {
        let menu = self.context_menu.open.as_ref()?;
        let level = menu.popups.len();
        let path = menu.open.get(..level)?.to_vec();
        let anchor = match level.checked_sub(1) {
            None => crate::popup::Anchor::At(menu.at.0, menu.at.1),
            Some(parent) => {
                let key = parent * LEVEL_STRIDE + path[parent];
                let geometry = Rc::downgrade(&menu.geometry);
                let row: Rc<dyn Fn() -> Option<gpui::Bounds<Pixels>>> =
                    match menu.side.as_ref().filter(|_| parent == 0) {
                        Some(side) => Rc::clone(&side.row),
                        None => {
                            Rc::new(move || geometry.upgrade()?.borrow().rows.get(&key).copied())
                        }
                    };
                crate::popup::Anchor::Beside {
                    parent: Rc::downgrade(&menu.popups[parent].state),
                    row,
                    pad: theme::s_4(),
                }
            }
        };
        Some((menu.serial, path, menu.owner?, anchor, menu.group.clone()))
    }

    /// Keeps the window just opened for the level at `path`, if the menu still shows that level.
    fn keep_menu_popup(
        &mut self,
        serial: u64,
        path: Vec<usize>,
        state: Option<Rc<crate::popup::PopupState>>,
    ) -> bool {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.serial == serial)
        else {
            return false;
        };
        let Some(state) = state else {
            menu.popup_failed = true;
            return false;
        };
        if menu.popups.len() != path.len() || !menu.open.starts_with(&path) {
            return false;
        }
        if path.is_empty() {
            // Its window made and drawn once (#1945): what is left is placing and showing it.
            menu.mark("its window made");
        }
        menu.popups.push(LevelPopup { path, state });
        true
    }

    /// What the window of the level at `path` of menu `serial` draws: the level, or the level
    /// fading out once the menu was dismissed. `None` once it is gone, and the window closes.
    fn render_menu_popup(
        &self,
        serial: u64,
        path: &[usize],
        max_h: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let level = path.len();
        let shows = |m: &&ContextMenu| m.serial == serial && m.open.starts_with(path);
        // One Settings left out of the main menu isn't there, so its pin says it isn't pinned.
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let mut pinned = settings.menu_pinned.clone();
        for hidden in &settings.menu_hidden {
            if let Some(name) = crate::menu_layout::item_of(hidden) {
                pinned.retain(|key| key != name);
            }
        }
        let id = path
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(".");
        if let Some(menu) = self.context_menu.open.as_ref().filter(shows) {
            // Fades in; replays when switching submenus.
            let panel = Self::render_menu_panel(menu, level, &pinned, max_h, window, cx);
            return Some(
                panel
                    .with_animation(
                        ElementId::Name(format!("menu-{serial}-{id}").into()),
                        crate::motion::menu_enter(),
                        crate::motion::fade_in,
                    )
                    .into_any_element(),
            );
        }
        let ghost = self
            .context_menu
            .closing
            .as_ref()
            .map(|g| &g.value)
            .filter(shows)?;
        // Dismissed: presses already go to what is below while it fades.
        crate::popup::pass_mouse_through(window);
        let panel = Self::render_menu_panel(ghost, level, &pinned, max_h, window, cx);
        Some(crate::motion::leave(
            panel,
            ElementId::Name(format!("menu-{serial}-{id}-leave").into()),
            0.,
            0.,
        ))
    }

    /// The steps of the menu coming up, for the log (#1945): its first frame, its window placed
    /// and shown, which happens after that, and the first frame with the other programs' items.
    fn log_menu_drawn(menu: &ContextMenu, level: usize, cx: &Context<Self>) {
        if level == 0 && !menu.drawn.replace(true) {
            menu.mark("drawn for the first time");
        }
        if level == 0 && menu.popups.first().is_some_and(|p| p.state.on_screen()) {
            menu.mark_once("on screen");
        }
        if menu.whole_request.is_some() {
            menu.mark_once("drawn with the other programs' items");
        }
        menu.moved_seen(|| cx.background_executor().now());
    }

    /// What `menu` says of pinning is on the screen, and isn't said again in a later one.
    fn pin_hint_drawn(menu: &ContextMenu, cx: &mut Context<Self>) {
        if !menu.pin_hint_shown.replace(true) {
            cx.defer(|cx| {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.pin_hint_seen = true, cx);
                });
            });
        }
    }

    /// One menu level: frame and rows. Row and frame bounds are recorded in `geometry` after paint
    /// for submenu alignment.
    fn render_menu_panel(
        menu: &ContextMenu,
        level: usize,
        pinned: &[String],
        max_h: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let entries = menu.level(level);
        Self::log_menu_drawn(menu, level, cx);
        // "More options" showing its one-time line: it doesn't come back.
        if level == 1 && menu.pin_hint && menu.open.first() == menu.shell_slot.as_ref() {
            Self::pin_hint_drawn(menu, cx);
        }
        // The strip about pinning, for the items in the main menu: it doesn't come back.
        let tip = (level == 0 && menu.pin_tip).then(|| {
            Self::pin_hint_drawn(menu, cx);
            Self::pin_tip_strip(menu, cx)
        });
        let current = level == menu.open.len();
        let open_here = menu.open.get(level).copied();
        let marks = entries.iter().any(MenuEntry::has_mark);
        let mut rows: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let highlighted = (current && menu.highlighted == Some(ix))
                    || open_here == Some(ix)
                    || menu.runs_soon(entry);
                Self::render_menu_row(menu, level, ix, entry, highlighted, marks, pinned, cx)
            })
            .collect();
        let mut footer = rows.split_off(footer_start(entries));
        // The icon row on top (#671): above the rows, the separator below it.
        let on_top = menu.icon_row_on_top(level);
        if on_top {
            footer.reverse();
        }
        let footer = (!footer.is_empty()).then(|| div().flex_none().children(footer));
        let (header, footer) = if on_top {
            (footer, None)
        } else {
            (None, footer)
        };
        // The tags: a box to type in above them, and the colors for a new one below.
        let tags = menu.tag_level() == Some(level);
        let header = if tags {
            Some(Self::render_menu_tag_box(menu, cx))
        } else {
            header.map(IntoElement::into_any_element)
        };
        let colors = tags
            .then(|| Self::render_menu_tag_colors(menu, window, cx))
            .flatten();
        let geometry = Rc::clone(&menu.geometry);
        // A level taller than the screen is capped at `max_h`: its rows scroll, and the icon
        // buttons above or below them stay in view. One that fits lays out as a plain stack.
        div()
            .id(("context-menu", level))
            .debug_selector(move || format!("context-menu-{level}"))
            .role(gpui::Role::Menu)
            .when(level == 0, |d| d.aria_label(t!("a11y.context_menu")))
            .occlude()
            .min_w(theme::menu_min_w())
            .max_w(widest())
            .max_h(max_h)
            .when(tags, |d| d.w(super::tags::width()))
            .flex()
            .flex_col()
            .py(theme::s_4())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .relative()
            .child(
                canvas(
                    move |bounds, _, _| {
                        geometry.borrow_mut().panels.insert(level, bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .children(tip)
            .children(header)
            // Only rows in here, one child per entry, so `scroll_to_item` takes an entry's index.
            // The measuring canvas stays outside: inside, set off by the padding, it made a level
            // that fits scroll by that much.
            .child(
                div()
                    .id(("context-menu-rows", level))
                    .min_h_0()
                    .when(tags, |d| d.max_h(super::tags::rows_height()))
                    .overflow_y_scroll()
                    .track_scroll(&menu.scroll(level))
                    .children(rows),
            )
            .children(colors)
            .children(footer)
    }

    /// The icon of an icon row's button in a box of its size, which the key is placed against. Every
    /// button has one (`decorate`), its program's own for another program's command.
    fn action_icon(menu: &ContextMenu, item: &MenuItem) -> gpui::Div {
        let (enabled, command) = (item.enabled, item.command);
        // With no name under the icon to underline a letter of, every letter is beside it.
        let access = item.access.map(|access| {
            if menu.icons_only {
                let key = access.key.to_uppercase().next();
                let key = key.unwrap_or(access.key);
                Access { key, at: None }
            } else {
                access
            }
        });
        div()
            .relative()
            .flex_none()
            .size(theme::icon())
            .children(item.icon.as_ref().map(|icon| {
                img(icon.shown())
                    .size(theme::icon())
                    .when(!enabled, |icon| icon.opacity(0.35))
            }))
            .children(item.glyph.map(|glyph| {
                svg()
                    .path(glyph.path())
                    .size(theme::icon())
                    .text_color(if enabled {
                        theme::text()
                    } else {
                        theme::text_disabled()
                    })
            }))
            .children(button_key(access, menu.cues).map(|key| key_badge(key, enabled, command)))
    }

    /// The row of icon buttons, at the top or the bottom of the level (#671): icon above label,
    /// equal widths; the icon alone, with its name while the pointer rests on it or the keys are on
    /// it, once the user put another command there (`ContextMenu::icons_only`). Resting on one
    /// closes a submenu left open by the row beside it, as resting on any row without a submenu
    /// does (#549).
    fn render_action_row(
        menu: &ContextMenu,
        level: usize,
        items: &[MenuItem],
        lit: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Above the rows it stays where it is when some come in.
        let on_top = menu.icon_row_on_top(level);
        let place = if on_top { 0 } else { usize::MAX };
        let count = items.len();
        let letters: usize = items.iter().map(|item| item.label.chars().count()).sum();
        let named = !menu.icons_only;
        let name = lit
            .filter(|_| !named && menu.keyboard)
            .and_then(|ix| Some(action_name(&items.get(ix)?.label, (ix, count), on_top)));
        div()
            .relative()
            .mx(theme::s_4())
            .px(action_room())
            .flex()
            .gap(theme::s_2())
            .children(items.iter().enumerate().map(|(ix, item)| {
                let command = item.command;
                let enabled = item.enabled;
                let soon = menu.item_runs_soon(item);
                div()
                    .id(("menu-action", ix))
                    .debug_selector(move || format!("menu-action-{command:?}"))
                    .a11y_menu_item(item.label.clone(), enabled, item.checked, lit == Some(ix))
                    .flex_1()
                    .px(action_room())
                    .py(theme::s_6())
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::s_4())
                    .rounded(theme::r_8())
                    .text_size(theme::fs_12())
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .text_color(theme::text_muted())
                            .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
                            .on_click(crate::popup::listener_in(
                                menu.owner,
                                cx,
                                move |this, event: &ClickEvent, window, cx| {
                                    if this.meant_for_another(event, level, place, cx) {
                                        return;
                                    }
                                    this.run_menu_command(
                                        click_command(command, event.modifiers().shift),
                                        window,
                                        cx,
                                    );
                                },
                            ))
                    })
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    // One that is on, which a row has a check for.
                    .when(item.checked, |d| d.bg(theme::wash()))
                    // The keyboard's highlight, as on a row, and one picked before it was read.
                    .when(lit == Some(ix) || soon, |d| {
                        d.bg(theme::wash_strong()).text_color(theme::text())
                    })
                    .when(!named, |d| {
                        d.tooltip(crate::workspace::tooltip(item.label.clone()))
                    })
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hover_row(level, ix, false, cx);
                        }
                    }))
                    .child(Self::action_icon(menu, item))
                    .when(named, |d| {
                        d.child(action_label(
                            access_text(
                                item.label.clone(),
                                button_text_access(item.access),
                                menu.cues,
                            ),
                            &item.label,
                            letters,
                            count,
                        ))
                    })
            }))
            .children(name)
            .into_any_element()
    }

    /// Whether `event`, a click on row `ix` of `level`, was meant for what was under the pointer
    /// until a moment ago (`recall.rs`). A key and a screen reader name the row they mean.
    fn meant_for_another(&self, event: &ClickEvent, level: usize, ix: usize, cx: &App) -> bool {
        let now = cx.background_executor().now();
        let menu = self.context_menu.open.as_ref();
        let moved = menu.is_some_and(|menu| menu.just_moved(level, ix, now));
        if moved && !event.is_keyboard() {
            log::info!("menu: a click on a row that just moved, ignored");
            return true;
        }
        false
    }

    /// The strip at the top of a menu with the items expanded, the first time: what the pins do,
    /// and a button to put it away.
    fn pin_tip_strip(menu: &ContextMenu, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("menu-pin-tip")
            .debug_selector(|| "menu-pin-tip".to_owned())
            .mx(theme::s_4())
            .mb(theme::s_4())
            .px(theme::s_8())
            .py(theme::s_6())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .bg(theme::signal_wash())
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(t!("menu.pin_tip").into_owned()),
            )
            .child(
                div()
                    .id("menu-pin-tip-ok")
                    .debug_selector(|| "menu-pin-tip-ok".to_owned())
                    .a11y_button(t!("menu.pin_tip_ok"))
                    .flex_none()
                    .px(theme::s_6())
                    .rounded(theme::r_4())
                    .cursor_pointer()
                    .text_color(theme::signal())
                    .hover(|s| s.bg(theme::wash()))
                    .child(t!("menu.pin_tip_ok").into_owned())
                    .on_click(crate::popup::listener_in(
                        menu.owner,
                        cx,
                        |this, _: &ClickEvent, _, cx| {
                            if let Some(menu) = this.context_menu.open.as_mut() {
                                menu.pin_tip = false;
                                menu.pin_flash = false;
                            }
                            cx.notify();
                        },
                    )),
            )
            .into_any_element()
    }

    /// Pin on Windows menu rows: shown while the row is under the pointer or the keys, and at
    /// rest only where [`pin_at_rest`] says (accent when pinned). `main`: on a row of the main
    /// menu, in one of the user's submenus too. `flash`: shown for a moment, once, to say where it
    /// is.
    fn pin_button(
        key: usize,
        main: bool,
        highlighted: bool,
        (pin, verb, on): (String, Option<String>, bool),
        group: SharedString,
        flash: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let flashing = !on && flash.is_some();
        let hidden = !pin_at_rest(on, main) && !highlighted && !flashing;
        let button = pin_look(("menu-pin", key), on)
            .when(hidden, |d| {
                d.invisible()
                    .group_hover(group.clone(), gpui::Styled::visible)
            })
            .when(flashing, |d| {
                d.group_hover(group.clone(), |s| gpui::Styled::opacity(s, 1.))
            })
            // Handled here so the row doesn't run its command or close the menu.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle_row_pin(&pin, verb.as_deref(), cx);
                }),
            );
        match flash.filter(|_| !on) {
            // Lit for a moment, then it fades out to what a pin is the rest of the time.
            Some(serial) => button
                .with_animation(
                    ("menu-pin-flash", usize::try_from(serial).unwrap_or(0)),
                    gpui::Animation::new(crate::motion::FLASH),
                    |el, t| {
                        gpui::Styled::opacity(
                            el.bg(theme::blend(theme::signal_wash(), theme::clear(), t)),
                            (1. - t).max(0.),
                        )
                    },
                )
                .into_any_element(),
            None => button.into_any_element(),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a row needs its menu, position, entry and highlight state, and draws its parts \
                  in order"
    )]
    fn render_menu_row(
        menu: &ContextMenu,
        level: usize,
        ix: usize,
        entry: &MenuEntry,
        highlighted: bool,
        marks: bool,
        pinned: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let MenuEntry::Actions(items) = entry {
            return Self::render_action_row(
                menu,
                level,
                items,
                highlighted.then_some(menu.action),
                cx,
            );
        }
        let Some(RowParts {
            label,
            access,
            danger,
            enabled,
            icon,
            checked,
            bold,
            shortcut,
            submenu,
            command,
            glyph,
            pin,
            tag,
        }) = RowParts::of(entry)
        else {
            if level == 0 && menu.is_idle_line(ix) {
                return div().into_any_element();
            }
            return div()
                // A screen reader tells the groups apart by the line, as the eye does.
                .id(("menu-line", level * LEVEL_STRIDE + ix))
                .role(gpui::Role::Splitter)
                .h(px(1.))
                .my(theme::s_4())
                .mx(theme::s_8())
                .bg(theme::line())
                .into_any_element();
        };
        let key = level * LEVEL_STRIDE + ix;
        let geometry = Rc::clone(&menu.geometry);
        let popups = menu.group.clone();
        let mark = marks.then(|| match tag {
            Some(color) => mark_box().child(tag_mark(color, theme::scaled_px(9.))),
            None => row_mark(icon, glyph, checked),
        });
        let end = (tag.is_some() && checked).then(check);
        let has = super::tags::is_tags(entry).then(|| menu.tag_colors());
        // Chevrons point left when this level's submenu opens to the left, and in a level that
        // itself opened to the left.
        let chevron_left = menu
            .popups
            .get(level + 1)
            .or_else(|| menu.popups.get(level))
            .is_some_and(|p| p.state.opens_left());
        let group: SharedString = format!("menu-row-{key}").into();
        // The first time the items are expanded, the pin of the first row flashes once.
        let flash = (level == 0 && menu.pin_flash && menu.flash_row(pinned) == Some(ix))
            .then_some(menu.serial);
        let pin_button = pin.map(|pin| {
            let verb = match entry {
                MenuEntry::Item(item) => item.verb.clone(),
                _ => None,
            };
            let on = pinned.contains(&pin) && !menu.pins_another(&pin, verb.as_deref());
            Self::pin_button(
                key,
                menu.is_main_level(level),
                highlighted,
                (pin, verb, on),
                group.clone(),
                flash,
                cx,
            )
        });
        div()
            .id(("menu-item", key))
            .debug_selector(move || format!("menu-row-{level}-{ix}"))
            .a11y_menu_item(label.clone(), enabled, checked, highlighted)
            .when(submenu, |d| {
                d.a11y_open_close(
                    menu.open.get(level) == Some(&ix),
                    cx.entity().downgrade(),
                    move |this, _, cx| this.a11y_toggle_submenu(level, ix, cx),
                )
            })
            .when_some(shortcut, gpui::StatefulInteractiveElement::aria_keyshortcuts)
            .group(group)
            .relative()
            .h(theme::h_ctl_sm() + theme::s_4())
            .mx(theme::s_4())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .when(submenu, |d| {
                d.child(
                    canvas(
                        move |bounds, _, cx| {
                            // The row moved (e.g. "Show more options" shifted down after a pin):
                            // its submenu moves along.
                            let old = geometry.borrow_mut().rows.insert(key, bounds);
                            if old != Some(bounds) {
                                popups.refresh(cx);
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .when(!enabled && !danger, |d| {
                d.text_color(theme::text_disabled())
            })
            .when(danger, |d| d.text_color(theme::danger()))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .when(highlighted, |d| d.bg(theme::wash_strong()))
                    .hover(|s| s.bg(theme::wash()))
                    .on_click(crate::popup::listener_in(
                        menu.owner,
                        cx,
                        move |this, event: &ClickEvent, window, cx| match command {
                            _ if this.meant_for_another(event, level, ix, cx) => {}
                            Some(command) => this.run_menu_command(
                                click_command(command, event.modifiers().shift),
                                window,
                                cx,
                            ),
                            None => this.click_submenu(level, ix, cx),
                        },
                    ))
            })
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                if *hovered
                    && this.pointer_has_moved(crate::popup::to_screen(window, window.mouse_position()))
                {
                    this.hover_row(level, ix, submenu && enabled, cx);
                }
            }))
            // A pointer resting on the row the menu opened under hovers it once it moves.
            .when(!menu.pointer_moved, |d| {
                d.on_mouse_move(cx.listener(
                    move |this, event: &gpui::MouseMoveEvent, window, cx| {
                        if this.pointer_has_moved(crate::popup::to_screen(window, event.position)) {
                            this.hover_row(level, ix, submenu && enabled, cx);
                        }
                    },
                ))
            })
            .children(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(bold, |d| d.font_weight(theme::FW_STRONG))
                    .child(access_text(label, access, menu.cues)),
            )
            .children(shortcut.map(|s| {
                div()
                    .flex_none()
                    .pl(theme::s_16())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(s)
            }))
            .children(pin_button)
            .children(end)
            .children(has)
            // Chevron points left when the submenu opens to the left.
            .when(submenu, |d| d.child(submenu_chevron(chevron_left)))
            .into_any_element()
    }
}

/// Where the part of a level that stays in view while its rows scroll begins: the row of icon
/// buttons at the end of its entries and the separator before it, drawn below the rows or, turned
/// round, above them (`ContextMenu::icon_row_on_top`). `entries.len()` when it has none.
pub(super) const fn footer_start(entries: &[MenuEntry]) -> usize {
    match entries {
        [.., MenuEntry::Separator, MenuEntry::Actions(_)] => entries.len() - 2,
        [.., MenuEntry::Actions(_)] => entries.len() - 1,
        _ => entries.len(),
    }
}

/// What a row draws (separators have none).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent parts a row may draw"
)]
struct RowParts {
    label: SharedString,
    access: Option<Access>,
    enabled: bool,
    icon: Option<MenuIcon>,
    checked: bool,
    bold: bool,
    danger: bool,
    shortcut: Option<&'static str>,
    submenu: bool,
    /// Submenu rows have no command; clicking opens the submenu.
    command: Option<MenuCommand>,
    glyph: Option<Icon>,
    /// Windows menu items: pin key (row shows a pin on the right).
    pin: Option<String>,
    /// A tag's row: its color.
    tag: Option<TagColor>,
}

/// Name of the menu level the keys move in: the context menu, or the submenu open innermost.
fn menu_a11y_label(menu: &ContextMenu) -> SharedString {
    let Some(&row) = menu.open.last() else {
        return t!("a11y.context_menu").into();
    };
    menu.level(menu.open.len() - 1)
        .get(row)
        .and_then(RowParts::of)
        .map_or_else(|| t!("a11y.context_menu").into(), |parts| parts.label)
}

/// The rows of the level the keys move in, as a screen reader is told them: items that aren't
/// drawn, under the element that has the keys, the highlighted one reported as focused.
///
/// The levels are drawn in popup windows that are never activated, and a screen reader follows
/// the focus of the active window only; the keys stay in the menu's own window, so its rows are
/// told from there too (#322).
///
/// Each row tells its key (Alt+Enter) and its access key (R) the way a Windows menu item does,
/// as UI Automation's `AcceleratorKey` and `AccessKey`, and the screen reader decides whether to
/// read them (#795). They come in the order they are drawn in: the icon buttons first when their
/// row is at the top (#671).
fn menu_a11y_items(menu: &ContextMenu) -> Vec<AnyElement> {
    let level = menu.open.len();
    let mut items = Vec::new();
    let mut buttons = Vec::new();
    for (ix, entry) in menu.level(level).iter().enumerate() {
        if let MenuEntry::Actions(actions) = entry {
            for (ax, item) in actions.iter().enumerate() {
                buttons.push(
                    div()
                        .id(("menu-a11y-action", ax))
                        .a11y_menu_item(
                            item.label.clone(),
                            item.enabled,
                            item.checked,
                            menu.highlighted == Some(ix) && menu.action == ax,
                        )
                        .when_some(item.shortcut, StatefulInteractiveElement::aria_keyshortcuts)
                        .when_some(item.access, |d, access| {
                            d.aria_access_key(access_key_text(access))
                        })
                        .into_any_element(),
                );
            }
        } else if let Some(parts) = RowParts::of(entry) {
            items.push(
                div()
                    .id(("menu-a11y-item", ix))
                    .a11y_menu_item(
                        parts.label,
                        parts.enabled,
                        parts.checked,
                        menu.highlighted == Some(ix),
                    )
                    .when(parts.submenu, |d| d.aria_expanded(false))
                    .when_some(
                        parts.shortcut,
                        StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(parts.access, |d, access| {
                        d.aria_access_key(access_key_text(access))
                    })
                    .into_any_element(),
            );
        }
    }
    if menu.icon_row_on_top(level) {
        buttons.append(&mut items);
        buttons
    } else {
        items.append(&mut buttons);
        items
    }
}

/// An access key as UI Automation's `AccessKey` gives it for a menu item: the letter, as the menu
/// underlines it ("R" for "Properties (R)").
pub(crate) fn access_key_text(access: Access) -> String {
    access.key.to_uppercase().collect()
}

impl RowParts {
    fn of(entry: &MenuEntry) -> Option<Self> {
        match entry {
            MenuEntry::Separator | MenuEntry::Actions(_) => None,
            MenuEntry::Item(it) => Some(Self {
                label: it.label.clone(),
                access: it.access,
                enabled: it.enabled,
                icon: it.icon.clone(),
                checked: it.checked,
                bold: it.bold,
                danger: it.danger,
                shortcut: it.shortcut,
                submenu: false,
                command: Some(it.command),
                glyph: it.glyph,
                pin: it.pin.clone(),
                tag: it.tag,
            }),
            MenuEntry::Submenu {
                label,
                access,
                enabled,
                icon,
                glyph,
                pin,
                ..
            } => Some(Self {
                label: label.clone(),
                access: *access,
                enabled: *enabled,
                icon: icon.clone(),
                checked: false,
                bold: false,
                danger: false,
                shortcut: None,
                submenu: true,
                command: None,
                glyph: *glyph,
                pin: pin.clone(),
                tag: None,
            }),
        }
    }
}

/// Icon or check mark on the left of a row. If any row in a level has one, the whole level reserves
/// the space.
fn row_mark(icon: Option<MenuIcon>, glyph: Option<Icon>, checked: bool) -> gpui::Div {
    mark_box()
        .children(icon.map(|icon| img(icon.shown()).size(theme::icon())))
        .children(glyph.filter(|_| !checked).map(|glyph| {
            svg()
                .path(glyph.path())
                .size(theme::icon())
                .text_color(theme::text_muted())
        }))
        .when(checked, |d| d.child(check()))
}

/// The room for a row's icon, bookmark or check.
fn mark_box() -> gpui::Div {
    div()
        .size(theme::icon())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
}

fn check() -> gpui::Svg {
    svg()
        .path(Icon::Check.path())
        .flex_none()
        .size(theme::icon())
        .text_color(theme::text_muted())
}

/// Chevron at the right of submenu rows; points left when the submenu opens to the left.
pub(crate) fn submenu_chevron(left: bool) -> impl IntoElement {
    svg()
        .path(Icon::ChevronRight.path())
        .size(theme::icon())
        .flex_none()
        .text_color(theme::text_subtle())
        .when(left, |svg| {
            svg.with_transformation(gpui::Transformation::rotate(gpui::radians(
                std::f32::consts::PI,
            )))
        })
}

/// The pin of a row, `on` when its command is pinned: how it looks and what it is called, in the
/// menus and where Settings arranges them. What a click does is the caller's.
pub(crate) fn pin_look(id: impl Into<gpui::ElementId>, on: bool) -> gpui::Stateful<gpui::Div> {
    let (name, color) = if on {
        (t!("menu.unpin_command"), theme::signal())
    } else {
        (t!("menu.pin_command"), theme::text_muted())
    };
    div()
        .id(id)
        .a11y_button(name.clone())
        .flex_none()
        .size(crate::theme::scaled_px(22.))
        .mr(-theme::s_4())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .cursor_pointer()
        .hover(|s| s.bg(theme::wash_strong()))
        .tooltip(crate::workspace::tooltip(name))
        .child(
            svg()
                .path(Icon::Pin.path())
                .size(theme::icon_sm())
                .text_color(color),
        )
}

/// Whether a row's pin is drawn while the row is neither under the pointer nor under the keys:
/// only a pinned command's, in "More options" and the submenus below it, where the lit pin says
/// which commands are pinned. In the `main` menu and the user's submenus in it, where pinned
/// commands sit as rows of their own, a pin shows only on the row the pointer or the keys are on:
/// lit on every pinned row, they made a column of pins down the menu (#822).
const fn pin_at_rest(on: bool, main: bool) -> bool {
    on && !main
}

#[cfg(test)]
mod tests {
    use super::pin_at_rest;

    #[test]
    fn pins_of_the_main_menu_show_only_on_the_row_in_use() {
        // The main menu: pinned or not, a pin waits for the pointer or the keys (#822).
        assert!(!pin_at_rest(true, true));
        assert!(!pin_at_rest(false, true));
        // "More options": a pinned command keeps its lit pin, the others show theirs on hover.
        assert!(pin_at_rest(true, false));
        assert!(!pin_at_rest(false, false));
    }

    /// A key after a Western label waits for the keyboard outside Windows; one under a letter of
    /// it, and the CJK form, are drawn as before.
    #[test]
    fn a_trailing_key_waits_for_the_keyboard_outside_windows() {
        use super::{Access, Cues, hides_trailing_key};
        let after = Access { key: 'X', at: None };
        let inside = Access {
            key: 'F',
            at: Some(8),
        };
        let mouse = Cues::opened(false, false);
        let keyboard = Cues::opened(true, false);
        assert_eq!(hides_trailing_key(after, mouse, "en"), cfg!(not(windows)));
        assert!(!hides_trailing_key(after, keyboard, "en"));
        assert!(!hides_trailing_key(after, mouse, "zh-TW"));
        assert!(!hides_trailing_key(inside, mouse, "en"));
    }
}
