//! Settings > Context menu: Arke's own menu entries in the menu's order, each dragged to reorder
//! the menu (#263) and turned off with its switch, with a live preview of the folder context menu
//! on the right.
//!
//! Core entries (open, cut, copy, rename, delete, paste, new) cannot be hidden.
//! Stores stable keys in `Settings::menu_hidden` and `Settings::menu_order` (`menu_order.rs`);
//! `explorer/menu/build.rs` applies them.
//!
//! The rows of the pinned Windows commands and of the "Open with" programs are Tab stops (#836):
//! Delete removes the row the keyboard is on, as its Remove button does, and the keyboard goes on
//! to the next row; Shift+Alt with the arrows, Home or End moves a pinned command, as dragging it
//! does, with the keyboard staying on it (`key_reorder.rs`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, Entity, FocusHandle, KeyBinding, Pixels,
    SharedString, Window, actions, canvas, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::settings_panel::{Browse, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::key_reorder::{KeyMove, MoveEarlier, MoveFirst, MoveLast, MoveLater};
use crate::keynav::KeyStop as _;
use crate::menu_order::{self, Slot};
use crate::reorder::Reorder;
use crate::settings::{Settings, SettingsStore};
use crate::text_input::TextInput;
use crate::theme::{self, UiFont as _};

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

/// The key context of a pinned command's or a program's row while it has the keyboard.
pub(crate) const ROW_CONTEXT: &str = "MenuPrefRow";

actions!(
    menuprefs,
    [
        /// Delete on a pinned command's or a program's row: removes it, as its Remove button
        /// does.
        RemoveRow
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("delete", RemoveRow, Some(ROW_CONTEXT))]);
}

/// The lists whose rows the keyboard stops on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RowList {
    /// The Windows commands pinned to the main menu.
    Pinned,
    /// The extra "Open with" programs.
    Programs,
}

impl RowList {
    /// Its rows' keys, in order: a pinned command's key, a program's path.
    fn keys(self, s: &Settings) -> Vec<String> {
        match self {
            Self::Pinned => s.menu_pinned.clone(),
            Self::Programs => s
                .open_with_extra
                .iter()
                .take(EXTRA_IDS.len())
                .map(|exe| exe.display().to_string())
                .collect(),
        }
    }

    /// Takes the row `key` out of the list.
    fn remove(self, key: &str, s: &mut Settings) {
        match self {
            Self::Pinned => s.menu_pinned.retain(|k| k != key),
            Self::Programs => s
                .open_with_extra
                .retain(|exe| exe.display().to_string() != key),
        }
    }
}

/// The keyboard on the rows of the pinned commands and the programs (#836), kept by the Settings
/// page: each row's focus by its list and key, so the keyboard stays on a row that moves and goes
/// on to the next one after Delete; and what screen readers were told of the last row moved.
#[derive(Clone, Default)]
pub(in crate::workspace) struct RowKeys {
    focus: Rc<RefCell<HashMap<(RowList, String), FocusHandle>>>,
    /// The row moved last, by key, and its new place as it is told ("2 of 6").
    said: Rc<RefCell<Option<(String, String)>>>,
}

impl RowKeys {
    /// The focus of each row of `list` drawn now (its `keys`): the one it had, or a new Tab stop.
    /// Rows no longer drawn let theirs go.
    fn handles(&self, list: RowList, keys: &[String], cx: &mut App) -> Vec<FocusHandle> {
        let mut focus = self.focus.borrow_mut();
        focus.retain(|(of, key), _| *of != list || keys.contains(key));
        keys.iter()
            .map(|key| {
                focus
                    .entry((list, key.clone()))
                    .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
                    .clone()
            })
            .collect()
    }

    /// What screen readers are told on the row `key`: its new place, if it was the last moved.
    fn said_on(&self, key: &str) -> Option<String> {
        self.said
            .borrow()
            .as_ref()
            .filter(|(moved, _)| moved == key)
            .map(|(_, text)| text.clone())
    }
}

/// `row` as a row the keyboard stops on (see the module docs), read by screen readers as an item
/// named `name`. `page`: where the keyboard goes when the last row of its list is removed.
fn keyed_row(
    row: gpui::Stateful<gpui::Div>,
    (list, key, name): (RowList, &str, SharedString),
    focus: &FocusHandle,
    (rows, page): (&RowKeys, &FocusHandle),
) -> gpui::Stateful<gpui::Div> {
    let said = rows.said_on(key);
    let remove = {
        let (rows, page, key) = (rows.clone(), page.clone(), key.to_owned());
        move |_: &RemoveRow, window: &mut Window, cx: &mut App| {
            remove_row(list, &key, (&rows, &page), window, cx);
        }
    };
    let row = row
        .a11y(gpui::Role::ListItem, name)
        .a11y_announce(|| said)
        .track_focus(focus)
        .key_stop()
        .key_context(ROW_CONTEXT)
        .on_action(remove);
    if list != RowList::Pinned {
        return row;
    }
    let mover = |to: KeyMove| {
        let (rows, key) = (rows.clone(), key.to_owned());
        move |cx: &mut App| move_pinned(&key, to, &rows, cx)
    };
    let (to_earlier, to_later, to_first, to_last) = (
        mover(KeyMove::Earlier),
        mover(KeyMove::Later),
        mover(KeyMove::First),
        mover(KeyMove::Last),
    );
    row.on_action(move |_: &MoveEarlier, _, cx| to_earlier(cx))
        .on_action(move |_: &MoveLater, _, cx| to_later(cx))
        .on_action(move |_: &MoveFirst, _, cx| to_first(cx))
        .on_action(move |_: &MoveLast, _, cx| to_last(cx))
}

/// Delete on the row `key` of `list`: removes it, and puts the keyboard on the row after it, or
/// the one before when it was the last; on the page when none is left.
fn remove_row(
    list: RowList,
    key: &str,
    (rows, page): (&RowKeys, &FocusHandle),
    window: &mut Window,
    cx: &mut App,
) {
    let keys = list.keys(&SettingsStore::global(cx).read(cx).settings);
    let Some(at) = keys.iter().position(|k| k == key) else {
        return;
    };
    let next = keys
        .get(at + 1)
        .or_else(|| at.checked_sub(1).and_then(|before| keys.get(before)))
        .and_then(|next| rows.focus.borrow().get(&(list, next.clone())).cloned());
    let key = key.to_owned();
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|s| list.remove(&key, s), cx);
    });
    window.focus(next.as_ref().unwrap_or(page), cx);
}

/// Shift+Alt with the arrows, Home or End on the pinned command `key`: it moves among the pinned
/// commands, saved as a drag saves it, and screen readers are told its new place (#836).
fn move_pinned(key: &str, to: KeyMove, rows: &RowKeys, cx: &mut App) {
    let pins = &SettingsStore::global(cx).read(cx).settings.menu_pinned;
    let count = pins.len();
    let Some(at) = pins.iter().position(|k| k == key) else {
        return;
    };
    let Some(place) = crate::key_reorder::target(at, count, to) else {
        return;
    };
    // The rows in between slide over, as in a drag.
    REORDER.with(Reorder::moving);
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |s| {
                if at < s.menu_pinned.len() && place < s.menu_pinned.len() {
                    let pin = s.menu_pinned.remove(at);
                    s.menu_pinned.insert(place, pin);
                }
            },
            cx,
        );
    });
    *rows.said.borrow_mut() = Some((
        key.to_owned(),
        crate::key_reorder::position_text(place, count),
    ));
}

/// One of Arke's menu entries in the list: dragged to reorder the menu, and with a switch to turn
/// it off unless it is a basic entry.
pub(crate) struct MenuPref {
    /// Key stored in settings (`menu_order::DEFAULT`).
    pub(crate) key: &'static str,
    /// The switch's element id; `None` for basic entries, which are always shown.
    switch_id: Option<&'static str>,
    icon: Icon,
    /// Locale keys of the menu's own labels for this entry, joined with " / " when one row covers
    /// several rows of the menu (#655): the list reads as the menu does.
    label: &'static [&'static str],
    note: Option<&'static str>,
}

/// The locale key of the menu's row that shows an item in the system's file manager, as
/// `explorer::menu::reveal_in_file_manager_label` picks it: File Explorer's name on Windows.
const REVEAL: &str = if cfg!(target_os = "linux") {
    "menu.reveal_in_file_manager"
} else {
    "menu.reveal_in_explorer"
};

/// The entries, in the built-in order (`menu_order::DEFAULT`).
pub(crate) const MENU_PREFS: &[MenuPref] = &[
    MenuPref {
        key: "open",
        switch_id: None,
        icon: Icon::Open,
        label: &["menu.open"],
        note: None,
    },
    MenuPref {
        key: "new_tab",
        switch_id: Some("menu-pref-new_tab"),
        icon: Icon::TabOpen,
        label: &["menu.open_in_new_tab"],
        note: Some("menupref.folders"),
    },
    MenuPref {
        key: "new",
        switch_id: None,
        icon: Icon::Plus,
        label: &["menu.new"],
        note: None,
    },
    MenuPref {
        key: "view",
        switch_id: Some("menu-pref-view"),
        icon: Icon::ViewList,
        label: &["menu.view", "settings.sort_by", "menu.refresh"],
        note: Some("menupref.blank"),
    },
    MenuPref {
        key: "search_folder",
        switch_id: Some("menu-pref-search_folder"),
        icon: Icon::Search,
        label: &["menu.search_in_folder"],
        note: Some("menupref.folders"),
    },
    MenuPref {
        key: "pin",
        switch_id: Some("menu-pref-pin"),
        icon: Icon::Pin,
        label: &["sidebar.add_favorite", "sidebar.remove_favorite"],
        note: None,
    },
    MenuPref {
        key: "terminal",
        switch_id: Some("menu-pref-terminal"),
        icon: Icon::Terminal,
        label: &["menu.open_terminal"],
        note: None,
    },
    MenuPref {
        key: "archive",
        switch_id: Some("menu-pref-archive"),
        icon: Icon::Zip,
        label: &["menu.compress", "menu.extract_here"],
        note: None,
    },
    MenuPref {
        key: "set_background",
        switch_id: Some("menu-pref-set_background"),
        icon: Icon::Image,
        label: &["menu.set_background"],
        note: Some("menupref.images"),
    },
    MenuPref {
        key: "import_settings",
        switch_id: Some("menu-pref-import_settings"),
        icon: Icon::Settings,
        label: &["menu.import_settings"],
        note: Some("menupref.json"),
    },
    MenuPref {
        key: "move_new_folder",
        switch_id: Some("menu-pref-move_new_folder"),
        icon: Icon::FolderPlus,
        label: &["menu.move_to_new_folder"],
        note: None,
    },
    MenuPref {
        key: "new_window",
        switch_id: Some("menu-pref-new_window"),
        icon: Icon::External,
        label: &["menu.open_new_window"],
        note: Some("menupref.folders"),
    },
    MenuPref {
        key: "open_with",
        switch_id: Some("menu-pref-open_with"),
        icon: Icon::OpenWith,
        label: &["menu.open_with_menu"],
        note: None,
    },
    MenuPref {
        key: "shelf",
        switch_id: Some("menu-pref-shelf"),
        icon: Icon::Shelf,
        label: &["menu.add_to_shelf"],
        note: None,
    },
    MenuPref {
        key: "cloud",
        switch_id: Some("menu-pref-cloud"),
        icon: Icon::Cloud,
        label: &["menu.keep_on_device", "menu.free_up_space"],
        note: Some("menupref.cloud_note"),
    },
    MenuPref {
        key: "copy_path",
        switch_id: Some("menu-pref-copy_path"),
        icon: Icon::CopyPath,
        label: &["menu.copy_path"],
        note: None,
    },
    MenuPref {
        key: "relative_path",
        switch_id: Some("menu-pref-relative_path"),
        icon: Icon::CopyPath,
        label: &["menu.copy_relative_path"],
        note: Some("menupref.tree"),
    },
    MenuPref {
        key: "reveal",
        switch_id: Some("menu-pref-reveal"),
        icon: Icon::Explorer,
        label: &[REVEAL],
        note: None,
    },
    MenuPref {
        key: "properties",
        switch_id: Some("menu-pref-properties"),
        icon: Icon::Info,
        label: &["menu.properties"],
        note: None,
    },
    MenuPref {
        key: "more_options",
        switch_id: Some("menu-pref-more_options"),
        icon: Icon::Menu,
        label: &["menu.more_options"],
        note: Some("menupref.more_note"),
    },
];

fn pref(key: &str) -> Option<&'static MenuPref> {
    MENU_PREFS.iter().find(|p| p.key == key)
}

fn hidden(s: &Settings, key: &str) -> bool {
    s.menu_hidden.iter().any(|k| k == key)
}

/// Switch handler: off adds the key to `menu_hidden`, on removes it.
fn toggle(key: &'static str) -> impl Fn(&mut Settings) + 'static {
    move |s: &mut Settings| {
        if let Some(at) = s.menu_hidden.iter().position(|k| k == key) {
            s.menu_hidden.remove(at);
        } else {
            s.menu_hidden.push(key.to_string());
        }
    }
}

/// A row of the lists that reorder by drag: whether it is a pinned command, and its key (an
/// entry's key, or a pinned command's pin key).
type RowKey = (bool, SharedString);

thread_local! {
    /// The drag to reorder the entries or the pinned commands, as the favorites tiles do
    /// (`arke_ui::reorder`): the row taken leaves its place empty, the others slide.
    static REORDER: Reorder<RowKey> = Reorder::default();
    /// How wide the list's rows were drawn, for the row that follows the pointer.
    static ROW_W: Cell<f32> = const { Cell::new(320.) };
}

/// A row being dragged to reorder the menu (#263): one of Arke's entries, or a pinned Windows
/// command among the others.
#[derive(Clone)]
struct DraggedMenuRow {
    key: SharedString,
    pinned: bool,
    icon: Icon,
    label: SharedString,
}

/// What follows the pointer: the row, lifted off the list.
struct MenuRowPreview {
    row: DraggedMenuRow,
    width: Pixels,
}

impl Render for MenuRowPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(self.width)
            .min_h(super::settings_panel::card_min_h())
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_16())
            .rounded(theme::r_8())
            // A drag preview: the overlay, lifted, no border.
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(super::settings_panel::row_icon(
                self.row.icon,
                theme::text_muted(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.row.label.clone()),
            )
    }
}

/// `row` dragged as `drag`: it takes the place of the rows of its list it is dragged over, saved
/// as it goes, so the preview follows; the other rows slide to their places and its own stays
/// empty while a copy follows the pointer, as with the favorites tiles (`arke_ui::reorder`). A
/// grip in the row's left padding shows on hover, so the rows read as draggable.
fn draggable(row: gpui::Stateful<gpui::Div>, drag: DraggedMenuRow) -> AnyElement {
    let (key, pinned) = (drag.key.clone(), drag.pinned);
    let row_key: RowKey = (pinned, key.clone());
    let lifted = REORDER.with(|r| r.is_lifted(&row_key));
    let group = SharedString::from(format!("menu-drag-{}-{key}", u8::from(pinned)));
    let slot_id = SharedString::from(format!("menu-slot-{}-{key}", u8::from(pinned)));
    let grip = div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .flex()
        .items_center()
        .debug_selector(|| "menu-row-grip".to_owned())
        .child(
            svg()
                .path(Icon::Grip.path())
                .flex_none()
                .size(theme::icon())
                .text_color(theme::text_muted()),
        )
        .when(!lifted, |d| {
            d.invisible()
                .group_hover(group.clone(), gpui::Styled::visible)
        });
    let row = crate::reorder::draggable(row.relative().group(group).child(grip), lifted)
        .on_drag(drag, |row, grab, _, cx| {
            REORDER.with(|r| r.lift((row.pinned, row.key.clone()), grab));
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let order = (settings.menu_pinned.clone(), settings.menu_order.clone());
            ORIGIN.with(|o| *o.borrow_mut() = Some(order));
            let width = px(ROW_W.get());
            cx.new(|_| MenuRowPreview {
                row: row.clone(),
                width,
            })
        })
        .on_drag_move(move |e: &DragMoveEvent<DraggedMenuRow>, _, cx| {
            reorder(&key, pinned, e, cx);
        });
    // The row's place: it takes the drop even under the row being dragged, which is hidden and
    // so takes none. Let go over the list, the row glides from under the pointer into its place.
    div()
        .id(slot_id)
        .flex()
        .flex_col()
        .child(REORDER.with(|r| r.item(row_key, row.into_any_element())))
        .on_drop(|row: &DraggedMenuRow, window, _| {
            let key = (row.pinned, row.key.clone());
            REORDER.with(|r| r.settle(key, window.mouse_position(), 1.));
            forget_reorder();
        })
        .into_any_element()
}

thread_local! {
    /// The menu's pinned rows and order as they were when a row drag started: the drag reorders
    /// them live, and Esc puts them back.
    static ORIGIN: std::cell::RefCell<Option<(Vec<String>, Vec<String>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The row drag is over: nothing to put back any more.
pub(super) fn forget_reorder() {
    ORIGIN.with(|o| *o.borrow_mut() = None);
}

/// Esc during a row drag: the rows go back to the order they had when it started.
pub(super) fn cancel_reorder(cx: &mut App) {
    let Some((pinned, order)) = ORIGIN.with(|o| o.borrow_mut().take()) else {
        return;
    };
    REORDER.with(Reorder::moving);
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |s| {
                s.menu_pinned = pinned;
                s.menu_order = order;
            },
            cx,
        );
    });
}

/// The dragged row is over row `key` of the list: it takes that row's place, once the pointer is
/// past the row's middle in the direction it moves (rows of different heights would otherwise
/// trade places back and forth).
fn reorder(key: &SharedString, pinned: bool, e: &DragMoveEvent<DraggedMenuRow>, cx: &mut App) {
    let dragged = e.drag(cx);
    if dragged.pinned != pinned || dragged.key == *key || !e.bounds.contains(&e.event.position) {
        return;
    }
    let dragged = dragged.key.clone();
    let past = |from: usize, to: usize| {
        let (y, middle) = (e.event.position.y, e.bounds.center().y);
        (to > from && y >= middle) || (to < from && y <= middle)
    };
    let settings = &SettingsStore::global(cx).read(cx).settings;
    if pinned {
        let pins = &settings.menu_pinned;
        let (Some(from), Some(to)) = (
            pins.iter().position(|p| *p == *dragged),
            pins.iter().position(|p| *p == **key),
        ) else {
            return;
        };
        if !past(from, to) {
            return;
        }
        // The rows that move slide from where they are.
        REORDER.with(Reorder::moving);
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    if from < s.menu_pinned.len() && to < s.menu_pinned.len() {
                        let pin = s.menu_pinned.remove(from);
                        s.menu_pinned.insert(to, pin);
                    }
                },
                cx,
            );
        });
    } else {
        let order = menu_order::resolve(&settings.menu_order);
        let (Some(from), Some(to)) = (
            order.iter().position(|k| *k == &*dragged),
            order.iter().position(|k| *k == &**key),
        ) else {
            return;
        };
        if !past(from, to) {
            return;
        }
        REORDER.with(Reorder::moving);
        let order = menu_order::stored(&menu_order::moved(&order, from, to));
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| s.menu_order = order, cx);
        });
    }
}

fn pref_row(ix: usize, pref: &'static MenuPref, s: &Settings) -> AnyElement {
    let on = pref.switch_id.is_none() || !hidden(s, pref.key);
    let row = div()
        .id(SharedString::from(format!("menu-row-{}", pref.key)))
        .debug_selector(move || format!("menu-row {}", pref.key))
        .min_h(super::settings_panel::card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
        .child(super::settings_panel::row_icon(
            pref.icon,
            if on {
                theme::text_muted()
            } else {
                theme::text_disabled()
            },
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .when(!on, |d| d.text_color(theme::text_muted()))
                        .child(label(pref)),
                )
                .children(pref.note.map(|note| {
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(t!(note).into_owned())
                })),
        )
        // The switch is named after the command it shows or hides (#322).
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::label_scope(label(pref).into()))
        })
        .children(pref.switch_id.map(|id| {
            div()
                .flex_none()
                .child(super::settings_panel::switch(id, on, toggle(pref.key)))
        }))
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        });
    let drag = DraggedMenuRow {
        key: pref.key.into(),
        pinned: false,
        icon: pref.icon,
        label: label(pref).into(),
    };
    draggable(row, drag)
}

/// "Reset": every entry on again, in the built-in order; shown only when something changed.
fn reset_button() -> AnyElement {
    crate::components::Button::new("menu-pref-reset", t!("menupref.reset").into_owned())
        .into_div()
        .on_click(|_, _, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(
                    |s| {
                        s.menu_hidden.clear();
                        s.menu_order.clear();
                    },
                    cx,
                );
            });
        })
        .into_any_element()
}

/// Context menu section: description, the entries on the left, preview on the right.
/// `keys`: the keyboard on the pinned commands' and programs' rows, and the page's own focus.
pub(super) fn menu_section(
    s: &Settings,
    app_input: &Entity<TextInput>,
    keys: (&RowKeys, &FocusHandle),
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> Vec<AnyElement> {
    // Before the rows: a drag that ended puts its row back.
    REORDER.with(|r| r.frame(cx.has_active_drag()));
    let rows: Vec<AnyElement> = menu_order::resolve(&s.menu_order)
        .into_iter()
        .filter_map(pref)
        .enumerate()
        .map(|(ix, pref)| pref_row(ix, pref, s))
        .collect();
    let list = div()
        .relative()
        .flex_1()
        .min_w(crate::theme::scaled_px(300.))
        .flex()
        .flex_col()
        .rounded(theme::r_8())
        .bg(theme::card())
        .border_1()
        .border_color(theme::line())
        .overflow_hidden()
        .child(
            canvas(
                |bounds, _, _| ROW_W.set(f32::from(bounds.size.width)),
                |_, (), _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .children(rows);
    let preview = div()
        .flex_none()
        .w(crate::theme::scaled_px(260.))
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("menupref.preview").to_string()),
        )
        .child(preview_menu(s));
    let changed = !s.menu_hidden.is_empty() || !s.menu_order.is_empty();
    let reset = changed.then(reset_button);
    let pinned = pinned_card(s, keys, cx);
    vec![
        div()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .child(
                div()
                    .flex_1()
                    // Wraps instead of running off the page's edge.
                    .min_w_0()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("menupref.intro").to_string()),
            )
            .children(reset)
            .into_any_element(),
        div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap(theme::s_16())
            .child(list)
            .child(preview)
            .into_any_element(),
        pinned,
        open_with_card(s, app_input, keys, window, cx),
    ]
}

/// Windows commands pinned to the main menu, each removable, dragged to reorder them. Pinning
/// happens via the pin button under "More options". Each row is a Tab stop: Delete removes it,
/// Shift+Alt with the arrows moves it (#836).
fn pinned_card(s: &Settings, keys: (&RowKeys, &FocusHandle), cx: &mut App) -> AnyElement {
    let focus = keys.0.handles(RowList::Pinned, &s.menu_pinned, cx);
    let rows: Vec<AnyElement> = s
        .menu_pinned
        .iter()
        .zip(focus)
        .enumerate()
        .map(|(ix, (key, focus))| {
            let remove = key.clone();
            let button = crate::components::Button::new(
                ("menu-pinned-remove", ix),
                t!("openwith.remove").into_owned(),
            )
            .into_div()
            .on_click(move |_: &ClickEvent, _, cx: &mut App| {
                let remove = remove.clone();
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|st| st.menu_pinned.retain(|k| *k != remove), cx);
                });
            });
            let row = super::settings_panel::row(
                Icon::Pin,
                SharedString::from(key.clone()),
                None,
                button.into_any_element(),
            );
            let selector = format!("menu-pinned {key}");
            let drag = DraggedMenuRow {
                key: key.clone().into(),
                pinned: true,
                icon: Icon::Pin,
                label: key.clone().into(),
            };
            // Known by its command, not its place: the keyboard stays on it as it moves.
            let el = div()
                .id(SharedString::from(format!("menu-pinned-row-{key}")))
                .debug_selector(move || selector);
            let el = keyed_row(
                el,
                (RowList::Pinned, key.as_str(), key.clone().into()),
                &focus,
                keys,
            );
            draggable(el.child(row), drag)
        })
        .collect();
    let rows = if rows.is_empty() {
        vec![super::settings_panel::row(
            Icon::Pin,
            t!("menupref.pinned_empty").into_owned().into(),
            None,
            div().into_any_element(),
        )]
    } else {
        rows
    };
    super::settings_panel::group_with(
        Some(t!("menupref.pinned_title")),
        Some(t!("menupref.pinned_desc")),
        rows,
    )
}

/// "Open with" apps: added by exe path, and removed again (Delete on a program's row too).
fn open_with_card(
    s: &Settings,
    input: &Entity<TextInput>,
    keys: (&RowKeys, &FocusHandle),
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let mut rows: Vec<AnyElement> = Vec::new();
    let names = RowList::Programs.keys(s);
    let focus = keys.0.handles(RowList::Programs, &names, cx);
    for (ix, ((exe, key), focus)) in s.open_with_extra.iter().zip(&names).zip(focus).enumerate() {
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
            (RowList::Programs, key.as_str(), name.clone().into()),
            &focus,
            keys,
        );
        rows.push(
            el.child(app_row(name, Some(key.clone()), button))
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
        .child(div().flex_none().child(control))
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

/// The entry's name in the list: the menu's own words (#655).
fn label_in(pref: &MenuPref, locale: &str) -> String {
    pref.label
        .iter()
        .map(|key| menu_label(key, locale))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn label(pref: &MenuPref) -> String {
    label_in(pref, &rust_i18n::locale())
}

/// A row of the preview (`None` in a list of them is a separator).
struct PreviewRow {
    /// Its key in settings (`None`: a pinned Windows command).
    key: Option<&'static str>,
    icon: Option<Icon>,
    text: String,
    submenu: bool,
}

const fn preview_row(key: Option<&'static str>, icon: Icon, text: String) -> PreviewRow {
    PreviewRow {
        key,
        icon: Some(icon),
        text,
        submenu: false,
    }
}

/// The folder context menu's rows in their built-in order, as `build_menu` makes them for one
/// folder.
fn preview_rows(s: &Settings) -> Vec<Option<PreviewRow>> {
    // The "Open with" row shows the first app the real menu would list, so the preview matches
    // the menu; the entry's own name until one is added.
    let open_with = crate::explorer::open_with_list(s)
        .into_iter()
        .next()
        .map_or_else(
            || t!("menu.choose_app").into_owned(),
            |app| t!("menu.open_with", name = app.name.as_str()).into_owned(),
        );
    let row = |key: &'static str, icon: Icon, label: &str| {
        Some(preview_row(Some(key), icon, t!(label).into_owned()))
    };
    vec![
        row("open", Icon::Open, "menu.open"),
        row("new_tab", Icon::TabOpen, "menu.open_in_new_tab"),
        None,
        Some(PreviewRow {
            submenu: true,
            ..preview_row(Some("new"), Icon::Plus, t!("menu.new").into_owned())
        }),
        row("search_folder", Icon::Search, "menu.search_in_folder"),
        None,
        row("pin", Icon::Pin, "sidebar.add_favorite"),
        row("terminal", Icon::Terminal, "menu.open_terminal"),
        None,
        Some(preview_row(
            Some("archive"),
            Icon::Zip,
            t!("menu.compress", name = "Photos.zip").into_owned(),
        )),
        row(
            "move_new_folder",
            Icon::FolderPlus,
            "menu.move_to_new_folder",
        ),
        None,
        row("new_window", Icon::External, "menu.open_new_window"),
        Some(preview_row(Some("open_with"), Icon::OpenWith, open_with)),
        row("shelf", Icon::Shelf, "menu.add_to_shelf"),
        row("copy_path", Icon::CopyPath, "menu.copy_path"),
        row("relative_path", Icon::CopyPath, "menu.copy_relative_path"),
        row("reveal", Icon::Explorer, REVEAL),
        row("properties", Icon::Info, "menu.properties"),
        None,
        Some(PreviewRow {
            key: Some("more_options"),
            icon: None,
            text: t!("menu.more_options").into_owned(),
            submenu: true,
        }),
    ]
}

/// Preview of the folder context menu: same order and look as the real one, hidden entries
/// omitted.
fn preview_menu(s: &Settings) -> AnyElement {
    let mut rows = preview_rows(s);
    // In the order dragged to, as `open_context_menu` applies it.
    if let Some(ranks) = menu_order::ranks(&s.menu_order) {
        let slot = |row: &Option<PreviewRow>| match row {
            None => Slot::Separator,
            Some(row) => row.key.map_or(Slot::Follow, Slot::Key),
        };
        rows = menu_order::arrange(rows, ranks, slot, || None);
    }
    let shown = |k: &str| menu_order::CORE.contains(&k) || !hidden(s, k);
    let mut kept: Vec<Option<PreviewRow>> = Vec::new();
    for row in rows {
        if row
            .as_ref()
            .is_some_and(|r| r.key.is_some_and(|k| !shown(k)))
        {
            continue;
        }
        // Pinned Windows commands go right above "More options", showing only the last path
        // segment like the real menu; a whole submenu as one (#88).
        if row.as_ref().is_some_and(|r| r.key == Some("more_options")) {
            for pin in &s.menu_pinned {
                let name = pin.rsplit(" › ").next().unwrap_or(pin).to_string();
                kept.push(Some(PreviewRow {
                    submenu: crate::explorer::pin_is_submenu(pin),
                    ..preview_row(None, Icon::Pin, name)
                }));
            }
        }
        // No leading or repeated separators.
        if row.is_none() && kept.last().is_none_or(Option::is_none) {
            continue;
        }
        kept.push(row);
    }
    while kept.last().is_some_and(Option::is_none) {
        kept.pop();
    }
    div()
        .py(theme::s_4())
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_2())
        .border_1()
        .border_color(theme::line())
        // As the menu opens down from the pointer, most of the time: the icon row on top (#671).
        .child(preview_actions())
        .children(kept.into_iter().map(preview_item))
        .into_any_element()
}

/// One row of the preview, or a separator.
fn preview_item(row: Option<PreviewRow>) -> AnyElement {
    let Some(row) = row else {
        return div()
            .my(theme::s_4())
            .mx(theme::s_8())
            .h(px(1.))
            .bg(theme::line())
            .into_any_element();
    };
    let key = row.key;
    let mark = div()
        .size(theme::icon_sm())
        .flex_none()
        .children(row.icon.map(|i| {
            svg()
                .path(i.path())
                .size(theme::icon_sm())
                .text_color(theme::text_muted())
        }));
    div()
        .when_some(key, |d, key| {
            d.debug_selector(move || format!("menu-preview {key}"))
        })
        .h(crate::theme::scaled_px(30.))
        .mx(theme::s_4())
        .px(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_4())
        .text_size(theme::fs_12())
        .child(mark)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(SharedString::from(row.text)),
        )
        .when(row.submenu, |d| {
            d.child(
                svg()
                    .path(Icon::ChevronRight.path())
                    .size(theme::icon_sm())
                    .text_color(theme::text_subtle()),
            )
        })
        .into_any_element()
}

/// The icon button row at the top (new folder, cut, copy, rename, delete), always shown.
fn preview_actions() -> AnyElement {
    let icons = [
        Icon::FolderPlus,
        Icon::Cut,
        Icon::Copy,
        Icon::Rename,
        Icon::Trash,
    ];
    div()
        .debug_selector(|| "menu-preview actions".to_owned())
        .mb(theme::s_4())
        .mx(theme::s_4())
        .pb(theme::s_4())
        .border_b_1()
        .border_color(theme::line())
        .flex()
        .justify_around()
        .children(icons.map(|i| {
            div()
                .size(crate::theme::scaled_px(28.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(i.path())
                        .size(theme::icon_sm())
                        .text_color(theme::text_muted()),
                )
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use crate::menu_order::{CORE, DEFAULT};

    /// Every language in the locale file.
    const LOCALES: [&str; 11] = [
        "en", "zh-TW", "zh-CN", "de", "es", "pt-BR", "ja", "ru", "fr", "ko", "th",
    ];

    /// Each row of the list is made of labels the real menu builds with the same keys, so the
    /// list and the menu can't drift apart (#655), and reads as them in every language.
    #[test]
    fn rows_are_named_as_the_menu_names_them() {
        // The menu's rows, its "Open with" submenu's row (#821), and the rows named in each
        // system's words (`menu.rs`: File Explorer or the file manager).
        let menu = [
            include_str!("../explorer/menu/build.rs"),
            include_str!("../explorer/menu/open_with.rs"),
            include_str!("../explorer/menu.rs"),
        ]
        .concat();
        for pref in super::MENU_PREFS {
            assert!(!pref.label.is_empty(), "{}", pref.key);
            for key in pref.label {
                assert!(
                    menu.contains(&format!("t!(\"{key}\"")),
                    "{}: the menu has no row named {key}",
                    pref.key
                );
            }
            for locale in LOCALES {
                let parts: Vec<String> = pref
                    .label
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

    /// The list has a row for every entry the order knows, in the built-in order; basic entries
    /// have no switch.
    #[test]
    fn every_entry_has_its_row() {
        let keys: Vec<&str> = super::MENU_PREFS.iter().map(|p| p.key).collect();
        assert_eq!(keys, DEFAULT);
        for pref in super::MENU_PREFS {
            assert_eq!(
                pref.switch_id.is_none(),
                CORE.contains(&pref.key),
                "{}",
                pref.key
            );
        }
    }
}
