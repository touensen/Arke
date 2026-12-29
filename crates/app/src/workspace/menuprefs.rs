// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Context menu: the names of Arke's own menu entries, as the menu names them (the
//! box of hidden entries of `menu_editor.rs` shows them), and the extra "Open with" programs.
//!
//! The rows of the "Open with" programs are a list, one Tab stop that the arrows go along (#2013):
//! Delete removes the row the keyboard is on, as its Remove button does, and the keyboard goes on
//! to the next row (#836).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, KeyBinding, SharedString, Window,
    actions, div, prelude::*,
};

use super::settings_panel::{Browse, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::menu_entries::{EntryDef, entry_def};
use crate::settings::{Settings, SettingsStore};
use crate::text_input::TextInput;
use crate::theme;

/// Element ids for the remove buttons (caps the custom apps).
const EXTRA_IDS: [&str; 12] = [
    "ow-extra-0",
    "ow-extra-1",
    "ow-extra-2",
    "ow-extra-3",
    "ow-extra-4",
    "ow-extra-5",
    "ow-extra-6",
    "ow-extra-7",
    "ow-extra-8",
    "ow-extra-9",
    "ow-extra-10",
    "ow-extra-11",
];

/// The key context of a program's row while it has the keyboard.
pub(crate) const ROW_CONTEXT: &str = "MenuPrefRow";

actions!(
    menuprefs,
    [
        /// Delete on a program's row: removes it, as its Remove button does.
        RemoveRow
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("delete", RemoveRow, Some(ROW_CONTEXT))]);
}

/// The programs' rows' keys, in order: each program's path.
fn program_keys(s: &Settings) -> Vec<String> {
    s.open_with_extra
        .iter()
        .take(EXTRA_IDS.len())
        .map(|exe| exe.display().to_string())
        .collect()
}

/// The keyboard on the programs' rows (#836), kept by the Settings page: each row's focus by its
/// key, so the keyboard goes on to the next row after Delete, and the row the keyboard was last
/// on: the rows are one Tab stop, the arrows go along them, as every list of rows in Settings
/// (`keynav::list_stop`).
#[derive(Clone, Default)]
pub(in crate::workspace) struct RowKeys {
    focus: Rc<RefCell<HashMap<String, FocusHandle>>>,
    last: Rc<RefCell<Option<String>>>,
}

impl RowKeys {
    /// The focus of each row drawn now (its `keys`), the one Tab stops at among them. Rows no
    /// longer drawn let theirs go.
    pub(in crate::workspace) fn handles(
        &self,
        keys: &[String],
        window: &Window,
        cx: &mut App,
    ) -> Rc<[FocusHandle]> {
        let mut handles: Vec<FocusHandle> = {
            let mut focus = self.focus.borrow_mut();
            focus.retain(|key, _| keys.contains(key));
            keys.iter()
                .map(|key| {
                    focus
                        .entry(key.clone())
                        .or_insert_with(|| cx.focus_handle().tab_index(0))
                        .clone()
                })
                .collect()
        };
        let mut last = self.last.borrow_mut();
        crate::keynav::list_stop(keys, &mut handles, &mut last, window, cx);
        handles.into()
    }
}

/// `row`, row `at` of a list (the programs, the user's commands) whose rows' focus are `stops`,
/// read by screen readers as an item named `name`; Delete runs `remove`.
pub(in crate::workspace) fn keyed_row(
    row: gpui::Stateful<gpui::Div>,
    name: SharedString,
    (stops, at): (&Rc<[FocusHandle]>, usize),
    remove: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let row = row.a11y(gpui::Role::ListItem, name);
    crate::keynav::list_row(row, Rc::clone(stops), at, crate::keynav::RowFocus::Ring)
        .key_context(ROW_CONTEXT)
        .on_action(move |_: &RemoveRow, window: &mut Window, cx: &mut App| remove(window, cx))
}

/// Delete on the program `key`: removes it, and puts the keyboard on the row after it, or the one
/// before when it was the last; on the page when none is left.
fn remove_row(
    key: &str,
    (rows, page): (&RowKeys, &FocusHandle),
    window: &mut Window,
    cx: &mut App,
) {
    let keys = program_keys(&SettingsStore::global(cx).read(cx).settings);
    let Some(at) = keys.iter().position(|k| k == key) else {
        return;
    };
    let next = keys
        .get(at + 1)
        .or_else(|| at.checked_sub(1).and_then(|before| keys.get(before)))
        .and_then(|next| rows.focus.borrow().get(next).cloned());
    let key = key.to_owned();
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |s| {
                s.open_with_extra
                    .retain(|exe| exe.display().to_string() != key);
            },
            cx,
        );
    });
    window.focus(next.as_ref().unwrap_or(page), cx);
}

/// The icon and name of entry `key`, as the menu names it.
pub(crate) fn entry_name(key: &str) -> Option<(Icon, String)> {
    let entry = entry_def(key)?;
    Some((entry.icon, label_in(entry, &rust_i18n::locale())))
}

/// Context menu section: the extra "Open with" programs (the order of the menus is arranged on a
/// page of its own, `menu_editor.rs`). `keys`: the keyboard on the programs' rows, and the page's
/// own focus.
pub(super) fn menu_section(
    s: &Settings,
    app_input: &Entity<TextInput>,
    keys: (&RowKeys, &FocusHandle),
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> Vec<AnyElement> {
    vec![open_with_card(s, app_input, keys, window, cx)]
}

/// "Open with" apps: added by exe path, and removed again (Delete on a program's row too).
fn open_with_card(
    s: &Settings,
    input: &Entity<TextInput>,
    keys: (&RowKeys, &FocusHandle),
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let mut programs: Vec<AnyElement> = Vec::new();
    let names = program_keys(s);
    let stops = keys.0.handles(&names, window, cx);
    for (ix, (exe, key)) in s.open_with_extra.iter().zip(&names).enumerate() {
        let remove = exe.clone();
        let button =
            crate::components::Button::new(EXTRA_IDS[ix], t!("openwith.remove").into_owned())
                .into_div()
                .on_click(move |_: &ClickEvent, _, cx: &mut App| {
                    let remove = remove.clone();
                    SettingsStore::global(cx).update(cx, |store, cx| {
                        store.update(|st| st.open_with_extra.retain(|p| *p != remove), cx);
                    });
                })
                .into_any_element();
        let name = crate::explorer::app_name(exe);
        let el = keyed_row(
            div()
                .id(SharedString::from(format!("openwith-row-{key}")))
                .debug_selector({
                    let key = key.clone();
                    move || format!("openwith-row {key}")
                }),
            name.clone().into(),
            (&stops, ix),
            {
                // Where the keyboard goes when the last row is removed: the page.
                let (rows, page, key) = (keys.0.clone(), keys.1.clone(), key.clone());
                move |window, cx| remove_row(&key, (&rows, &page), window, cx)
            },
        );
        programs.push(
            el.when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
                .child(app_row(name, Some(key.clone()), button))
                .into_any_element(),
        );
    }
    // The programs are one list for screen readers, as for the keyboard.
    let mut rows: Vec<AnyElement> = Vec::new();
    if !programs.is_empty() {
        rows.push(
            div()
                .id("openwith-list")
                .a11y(gpui::Role::List, t!("openwith.title"))
                .flex()
                .flex_col()
                .children(programs)
                .into_any_element(),
        );
    }
    let field = crate::components::field(input, window, cx)
        .mt(theme::s_4())
        .into_any_element();
    // Last row: paste a path, or browse for the program. The + and the button line up with the
    // text box, not with the label and box together (#281).
    let beside_field = |d: gpui::Div| d.flex_none().h(theme::h_ctl()).flex().items_center();
    rows.push(
        div()
            .min_h(super::settings_panel::card_min_h())
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .items_end()
            .gap(theme::s_16())
            .child(beside_field(div()).child(super::settings_panel::row_icon(
                Icon::Plus,
                theme::text_muted(),
            )))
            .child(super::settings_panel::row_text(
                t!("openwith.add").into_owned().into(),
                Some(field),
            ))
            .child(
                beside_field(div()).child(super::settings_panel::text_button(
                    "openwith-browse",
                    t!("settings.browse"),
                    cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Browse(Browse::OpenWithProgram));
                    }),
                )),
            )
            .into_any_element(),
    );
    super::settings_panel::group(Some(t!("openwith.title")), rows)
}

/// One app row in the settings row format: icon, name plus path, control on the right.
fn app_row(name: String, path: Option<String>, control: AnyElement) -> AnyElement {
    let icon = super::settings_panel::row_icon(Icon::OpenWith, theme::text_muted());
    div()
        .min_h(super::settings_panel::card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::label_scope(name.clone().into()))
        })
        .child(icon)
        .child(super::settings_panel::row_text(
            name.into(),
            path.map(|p| {
                div()
                    .truncate()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(p)
                    .into_any_element()
            }),
        ))
        .child(super::settings_panel::row_control(control))
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
        .into_any_element()
}

/// One label of the real menu, as it reads there (the archive's name is an example one).
fn menu_label(key: &str, locale: &str) -> String {
    if key == "menu.compress" {
        t!("menu.compress", name = "Photos.zip", locale = locale).into_owned()
    } else {
        t!(key, locale = locale).into_owned()
    }
}

/// The entry's name: the menu's own words (#655).
fn label_in(entry: &EntryDef, locale: &str) -> String {
    (entry.labels.iter())
        .map(|key| menu_label(key, locale))
        .collect::<Vec<_>>()
        .join(" / ")
}

#[cfg(test)]
mod tests {
    /// Each entry's name is made of labels the real menu builds with the same keys, so the names
    /// and the menu can't drift apart (#655), and reads as them in every language.
    #[test]
    fn rows_are_named_as_the_menu_names_them() {
        // The menu's rows, its "Open with" submenu's row (#821), and the rows named in each
        // system's words (`menu.rs`: File Explorer or the file manager).
        let menu = [
            include_str!("../explorer/menu/build.rs"),
            include_str!("../explorer/menu/open_with.rs"),
            include_str!("../explorer/menu/tags.rs"),
            include_str!("../explorer/menu.rs"),
            // The rows of a place's menu, and the samples Settings draws.
            include_str!("../explorer/menu/sample.rs"),
            include_str!("sidebar/menu.rs"),
        ]
        .concat();
        for pref in crate::menu_entries::ENTRY_DEFS {
            assert!(!pref.labels.is_empty(), "{}", pref.key);
            for key in pref.labels {
                // "Paste into folder" only names the entry: the row reads "Paste", as the empty
                // space's does, which this name tells apart from it.
                assert!(
                    *key == "menu.paste_into" || menu.contains(&format!("t!(\"{key}\"")),
                    "{}: the menu has no row named {key}",
                    pref.key
                );
            }
            for locale in arke_lang::codes() {
                let parts: Vec<String> = pref
                    .labels
                    .iter()
                    .map(|key| super::menu_label(key, locale))
                    .collect();
                assert_eq!(
                    super::label_in(pref, locale),
                    parts.join(" / "),
                    "{} in {locale}",
                    pref.key
                );
                assert!(
                    parts
                        .iter()
                        .all(|p| !p.is_empty() && !p.starts_with("menu.")),
                    "{} in {locale}: {parts:?}",
                    pref.key
                );
            }
        }
    }
}
