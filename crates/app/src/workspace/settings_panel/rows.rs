// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The rows and controls every settings page is built from: cards, groups, switches, dropdowns
//! and expanders, drawn with `arke_ui::components`. Each row notes itself for the search as it is
//! built (`search.rs`), and a row whose setting differs from its default puts its "↺" before its
//! control (`reset.rs`).

use std::borrow::Cow;
use std::rc::Rc;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, Context, Entity, SharedString,
    UniformListScrollHandle, WeakEntity, Window, anchored, canvas, deferred, div, point,
    prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use super::{SettingsPanel, reset, search};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
pub(super) use crate::components::dropdown::{max_h as dropdown_max_h, min_w as dropdown_min_w};
use crate::keynav::KeyStop as _;
use crate::settings::{Settings, SettingsStore};
use crate::text_input::TextInput;
use crate::theme;

/// Minimum row height on every settings page (one or two lines of text), matching Windows 11
/// Settings.
pub(in crate::workspace) fn card_min_h() -> gpui::Pixels {
    crate::theme::scaled_px(64.)
}
/// Width of the icon column at the start of each row, so titles line up whatever the icon.
pub(in crate::workspace) fn icon_col() -> gpui::Pixels {
    crate::theme::scaled_px(20.)
}

/// What selecting a dropdown option does (change a setting, or act, like resizing a journal).
pub(super) type Applier = std::rc::Rc<dyn Fn(&mut App)>;

/// Font for each option's label, by option index (the font list draws each name in its font).
pub(super) type OptionFont = std::rc::Rc<dyn Fn(usize) -> Option<SharedString>>;

/// Open dropdown: its id, keyboard cursor, and per-option appliers for arrow keys and Enter.
pub(super) struct Dropdown {
    pub(super) id: &'static str,
    pub(super) cursor: usize,
    /// Whether the cursor is shown: only once an arrow key moved it. Opened with the mouse, the
    /// row under the pointer is the only one lit, as in a Windows combo box; the current row lit
    /// next to the hovered one read as two selections.
    pub(super) keyboard: bool,
    pub(super) options: Vec<Applier>,
    /// The window its list is drawn in (`popup.rs`).
    pub(super) popup: crate::popup::Single,
    /// Where a right-click opened it (a row's menu), in the window; `None` opens it under the
    /// control it belongs to.
    pub(super) at: Option<gpui::Point<gpui::Pixels>>,
}

/// Draws an open dropdown's list.
pub(super) type PanelBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// Slide distance for the page's small animations (dropdowns, expanders, category changes). See
/// `motion.rs`.
pub(super) const ANIM_SLIDE: f32 = crate::motion::NUDGE;

pub(super) fn anim() -> Animation {
    crate::motion::enter()
}

/// Lists longer than this only build the rows in view (hundreds of fonts, each in its own font).
pub(super) const LONG_LIST: usize = 12;
/// Width of the font list, which shows a sample next to each name.
pub(super) fn font_list_w() -> gpui::Pixels {
    crate::theme::width_for_text(380.)
}

/// Context for drawing controls: the open dropdown, who to update, and the viewport size
/// (the outside layer has to cover it).
pub(in crate::workspace) struct Ui {
    /// Open dropdown and the keyboard cursor in it, while shown.
    pub(super) open: Option<(&'static str, Option<usize>)>,
    /// The view whose dropdown this is.
    pub(super) view: WeakEntity<SettingsPanel>,
    pub(super) viewport: gpui::Size<gpui::Pixels>,
    pub(super) list_scroll: UniformListScrollHandle,
    /// The scrollbar of that list.
    pub(super) list_scrollbar: crate::scrollbar::ScrollbarDrag,
    /// The open dropdown puts its list here.
    pub(super) panel: Rc<std::cell::RefCell<Option<PanelBuilder>>>,
    /// Every dropdown records where its button is.
    pub(super) buttons:
        Rc<std::cell::RefCell<std::collections::HashMap<&'static str, gpui::Bounds<gpui::Pixels>>>>,
}

/// Opens (`Some`) or closes the dropdown.
pub(super) fn set_dropdown(
    view: &WeakEntity<SettingsPanel>,
    dropdown: Option<Dropdown>,
    cx: &mut App,
) {
    let _ = view.update(cx, |this, cx| {
        this.dropdown = dropdown;
        cx.notify();
    });
}

/// Changes a setting: applies now, saves in the background shortly after.
pub(in crate::workspace) fn set(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
}

/// A line under a card's title row for one more of its choices: lined up with the title, without
/// an icon of its own.
pub(super) fn sub_row(title: Cow<'static, str>, control: AnyElement) -> AnyElement {
    sub_row_with(title, None, control)
}

/// [`sub_row`] with a second line under the title.
pub(super) fn sub_row_with(
    title: Cow<'static, str>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    sub_row_from(under_title(), title, desc, control)
}

/// Where a row under a card's title starts: below the title, past the icon.
pub(super) fn under_title() -> gpui::Pixels {
    theme::s_16() + icon_col() + theme::s_16()
}

/// [`sub_row_with`] starting at `left`, to line up with what is above it.
pub(super) fn sub_row_from(
    left: gpui::Pixels,
    title: Cow<'static, str>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    let title = SharedString::from(title.into_owned());
    let spoken = desc.as_ref().map(|d| SharedString::from(d.to_string()));
    let lit = search::note(&title, spoken.as_deref());
    let reset = reset::take_reset(false);
    let row = div()
        .pl(left)
        .pr(theme::s_16())
        .pb(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16());
    let row = read_row(row, &title, spoken, |row| {
        row.child(text_column(title.clone(), desc.map(plain_desc)))
            .children(reset)
            .child(row_control(control))
    });
    search::light(row, lit)
}

/// A text box for an external program's command line (`external.rs`), narrower where the row has
/// less room.
pub(super) fn command_field((input, focused): (&Entity<TextInput>, bool)) -> AnyElement {
    crate::components::field_frame(focused)
        .w(theme::width_for_text(240.))
        .max_w_full()
        .child(input.clone())
        .into_any_element()
}

/// A settings group: small heading, one box, hairlines between rows, as in Windows 11 Settings.
pub(in crate::workspace) fn group(
    title: Option<Cow<'static, str>>,
    rows: Vec<AnyElement>,
) -> AnyElement {
    group_with(title, None, rows)
}

/// [`group`] with a one-line note under the heading (outside the box, so every row in the box
/// keeps the same row format).
pub(in crate::workspace) fn group_with(
    title: Option<Cow<'static, str>>,
    note: Option<Cow<'static, str>>,
    rows: Vec<AnyElement>,
) -> AnyElement {
    let rows = rows.into_iter().enumerate().map(|(ix, row)| {
        div()
            .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
            .child(row)
    });
    let title = title.map(|t| SharedString::from(t.into_owned()));
    let lit = title
        .as_ref()
        .and_then(|t| search::note(t, note.as_deref()));
    let heading = (title.is_some() || note.is_some()).then(|| {
        let heading = div()
            .pt(theme::s_16())
            .pb(theme::s_8())
            .px(theme::s_4())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .children(title.map(|t| {
                // A heading screen readers can jump between (#322).
                div()
                    .id(SharedString::from(format!("group-title-{t}")))
                    .a11y(gpui::Role::Heading, t.clone())
                    .aria_level(2)
                    .text_size(theme::fs_13())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text_muted())
                    .child(t)
            }))
            .children(note.map(|n| {
                let spoken = n.to_string();
                div()
                    .id(SharedString::from(format!("group-note-{n}")))
                    .a11y_text_only(move || spoken)
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(SharedString::from(n.into_owned()))
            }));
        search::light(heading, lit)
    });
    div()
        .flex()
        .flex_col()
        .children(heading)
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(theme::r_8())
                .bg(theme::card())
                .border_1()
                .border_color(theme::line())
                .overflow_hidden()
                .children(rows),
        )
        .into_any_element()
}

/// A settings row: icon, name (and short description), control on the right. Used inside [`group`].
pub(in crate::workspace) fn card(
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Option<Cow<'static, str>>,
    control: AnyElement,
) -> AnyElement {
    let spoken = desc.as_ref().map(|d| SharedString::from(d.to_string()));
    row_with(icon, title.into(), desc.map(plain_desc), spoken, control)
}

/// The one row layout every settings page uses: icon column, title over an optional second line,
/// control on the right; at least [`card_min_h()`] tall and vertically centered.
pub(in crate::workspace) fn row(
    icon: Icon,
    title: SharedString,
    desc: Option<AnyElement>,
    control: AnyElement,
) -> AnyElement {
    row_with(icon, title, desc, None, control)
}

/// [`row`] with the second line as text too, which screen readers read with the control and with
/// the title ([`read_row`]).
pub(super) fn row_with(
    icon: Icon,
    title: SharedString,
    desc: Option<AnyElement>,
    spoken: Option<SharedString>,
    control: AnyElement,
) -> AnyElement {
    let lit = search::note(&title, spoken.as_deref());
    let reset = reset::take_reset(false);
    let row = div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16());
    let row = read_row(row, &title, spoken, |row| {
        row.child(row_icon(icon, theme::text_muted()))
            .child(text_column(title.clone(), desc))
            .children(reset)
            .child(row_control(control))
    });
    search::light(row, lit)
}

/// A row whose choices are drawn under its title rather than beside it (the theme's tiles, the
/// accent's swatches): the title row as [`card`] with the name of the `chosen` one on its right,
/// where the choices don't show their names, and `body` under it, lined up with the title.
pub(super) fn row_over(
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Option<Cow<'static, str>>,
    chosen: Option<String>,
    body: AnyElement,
) -> AnyElement {
    let chosen = div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .children(chosen.map(readable))
        .into_any_element();
    div()
        .flex()
        .flex_col()
        .child(card(icon, title, desc, chosen))
        .child(
            div()
                .pl(under_title())
                .pr(theme::s_16())
                .pb(theme::s_16())
                .child(body),
        )
        .into_any_element()
}

/// The control at the end of a row, after [`row_text`]: as wide as it wants while the title has
/// its room, narrower past that (#1825). What is in it then gives way: a dropdown's or a button's
/// text ends in "…", chips (#313) and [`two_controls`] go onto more lines.
pub(in crate::workspace) fn row_control(control: impl IntoElement) -> gpui::Div {
    div().min_w_0().child(control)
}

/// Two controls at the end of a row, `gap` apart: the second under the first where the row hasn't
/// the room for both side by side.
pub(super) fn two_controls(
    first: impl IntoElement,
    gap: gpui::Pixels,
    second: impl IntoElement,
) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_y(theme::s_8())
        .child(row_control(first))
        // Room before it rather than a gap between: the row's width then adds up the same when it
        // is measured and when it is laid out, so a rounding never wraps two that fit.
        .child(row_control(second).ml(gap))
        .into_any_element()
}

/// Icon centered in the fixed icon column.
pub(in crate::workspace) fn row_icon(icon: Icon, color: gpui::Rgba) -> gpui::Div {
    div()
        .w(icon_col())
        .flex_none()
        .flex()
        .justify_center()
        .child(
            svg()
                .path(icon.path())
                .flex_none()
                .size(theme::icon())
                .text_color(color),
        )
}

/// Title and an optional second line. They keep a third of the row whatever is beside them
/// ([`row_control`]): squeezed, the words broke to a letter a line (#313, #1825).
pub(in crate::workspace) fn row_text(title: SharedString, desc: Option<AnyElement>) -> gpui::Div {
    let name = title.clone();
    text_column_of(name, readable(title), desc)
}

/// [`row_text`] in a row whose words are read from all over it ([`read_row`]).
pub(in crate::workspace) fn text_column(
    title: SharedString,
    desc: Option<AnyElement>,
) -> gpui::Div {
    text_column_of(title.clone(), title.into_any_element(), desc)
}

fn text_column_of(name: SharedString, title: AnyElement, desc: Option<AnyElement>) -> gpui::Div {
    div()
        .debug_selector(move || format!("row-text {name}"))
        .flex_1()
        .min_w(gpui::relative(1. / 3.))
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(title)
        .children(desc)
}

/// [`row_text`] for a path: on one line, cut short with "…" where the row hasn't the room (a path
/// has no spaces to wrap at, so it would run under the row's button), whole in a tooltip.
pub(in crate::workspace) fn row_path_text(
    id: gpui::ElementId,
    path: SharedString,
    desc: Option<AnyElement>,
) -> gpui::Div {
    let name = path.clone();
    div()
        .debug_selector(move || format!("row-text {name}"))
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .id(id)
                .min_w_0()
                .truncate()
                .tooltip(crate::workspace::tooltip(path.clone()))
                .child(path),
        )
        .children(desc)
}

/// Second line of a row: a short description or status.
pub(in crate::workspace) fn row_desc(text: Cow<'static, str>) -> AnyElement {
    desc_line(readable(text.into_owned()))
}

/// [`row_desc`] in a row whose words are read from all over it ([`read_row`]).
fn plain_desc(text: Cow<'static, str>) -> AnyElement {
    desc_line(SharedString::from(text.into_owned()).into_any_element())
}

fn desc_line(text: AnyElement) -> AnyElement {
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(text)
        .into_any_element()
}

thread_local! {
    /// The settings row being drawn (its key) and how many of its texts have a node so far, so
    /// each text gets an id of its own that stays the same from frame to frame.
    static ROW_TEXTS: std::cell::Cell<Option<(&'static str, usize)>> =
        const { std::cell::Cell::new(None) };
}

/// The registry row with `key` is about to be drawn: its texts become text nodes (see
/// [`readable`]).
pub(super) fn begin_texts(key: &'static str) {
    ROW_TEXTS.set(Some((key, 0)));
}

/// The row is drawn.
pub(super) fn end_texts() {
    ROW_TEXTS.set(None);
}

/// The id of the next text node of the registry row being drawn: its key makes it unique. `None`
/// outside one, and while no screen reader is attached.
fn next_text_id() -> Option<SharedString> {
    let (key, n) = crate::a11y::active().then(|| ROW_TEXTS.get()).flatten()?;
    ROW_TEXTS.set(Some((key, n + 1)));
    Some(SharedString::from(format!("row-text-{key}-{n}")))
}

/// Text on a settings page a screen reader reaches: with the pointer on it or moving by text it
/// is read. For what a control's name doesn't say: a heading in an open card, a state, a note.
/// Only in rows drawn through the registry ([`next_text_id`]); elsewhere the text is drawn as it
/// is.
pub(in crate::workspace) fn readable(text: impl Into<SharedString>) -> AnyElement {
    let text = text.into();
    match next_text_id() {
        Some(id) => crate::a11y::readable(id, text),
        None => text.into_any_element(),
    }
}

/// A settings row holding what `fill` puts in it, read as one whole (`a11y::read_row`): its title
/// and second line anywhere on it, its control named after them. Its title is drawn with
/// [`text_column`].
pub(in crate::workspace) fn read_row(
    row: gpui::Div,
    title: &SharedString,
    desc: Option<SharedString>,
    fill: impl FnOnce(gpui::Div) -> gpui::Div,
) -> gpui::Div {
    crate::a11y::read_row(row, next_text_id(), title, desc, fill)
}

/// Dropdown for picking one of a few options. The button shows the current value; the list checks the selected one.
/// While open, an invisible layer covers the rest so an outside click only closes the menu.
pub(in crate::workspace) fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, Cow<'static, str>)],
    current: T,
    apply: impl Fn(&mut Settings, T) + Clone + 'static,
    ui: &Ui,
) -> AnyElement {
    choice_with(
        id,
        options,
        current,
        move |value, cx| {
            let apply = apply.clone();
            set(cx, move |st| apply(st, value));
        },
        None,
        ui,
    )
}

/// [`choice`] where picking runs `pick` (not necessarily a setting), and `fonts` optionally gives
/// each option's label its own font.
pub(in crate::workspace) fn choice_with<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, Cow<'static, str>)],
    current: T,
    pick: impl Fn(T, &mut App) + Clone + 'static,
    fonts: Option<OptionFont>,
    ui: &Ui,
) -> AnyElement {
    choice_core(id, options, current, &[], pick, fonts, ui)
}

/// An option of [`choice_flagged`] that is a switch.
pub(in crate::workspace) struct Flag<T> {
    pub(in crate::workspace) value: T,
    /// Checked.
    pub(in crate::workspace) on: bool,
    /// Flipping it changes something; greyed out otherwise.
    pub(in crate::workspace) usable: bool,
}

/// [`choice_with`] where the last options are switches, not alternatives to `current`: each of
/// `toggles` is one of `options`, checked while on, and picking it flips it (`pick` is told, as
/// for any option). The arrow keys of the closed button don't step onto them.
pub(in crate::workspace) fn choice_flagged<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, Cow<'static, str>)],
    (current, toggles): (T, &[Flag<T>]),
    pick: impl Fn(T, &mut App) + Clone + 'static,
    ui: &Ui,
) -> AnyElement {
    choice_core(id, options, current, toggles, pick, None, ui)
}

#[expect(
    clippy::too_many_lines,
    reason = "Button, list and outside layer are parts of one control; splitting them makes it harder to read"
)]
fn choice_core<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, Cow<'static, str>)],
    current: T,
    toggles: &[Flag<T>],
    pick: impl Fn(T, &mut App) + Clone + 'static,
    fonts: Option<OptionFont>,
    ui: &Ui,
) -> AnyElement {
    // The alternatives come first: the arrow keys of the closed button step through those.
    let steps = options.len().saturating_sub(toggles.len());
    let switched_on: Vec<T> = toggles.iter().filter(|f| f.on).map(|f| f.value).collect();
    let greyed: Vec<T> = toggles
        .iter()
        .filter(|f| !f.usable)
        .map(|f| f.value)
        .collect();
    let (open, cursor) = match ui.open {
        Some((open, cursor)) if open == id => (true, cursor),
        _ => (false, None),
    };
    let at = options
        .iter()
        .position(|(value, _)| *value == current)
        .unwrap_or(0);
    let label = options
        .iter()
        .find(|(value, _)| *value == current)
        .map_or_default(|(_, label)| label.to_string());
    let label_font = fonts.as_ref().and_then(|font| font(at));
    let view = ui.view.clone();
    let long = options.len() > LONG_LIST;
    // A screen reader reads the option the keys are on, which is in another window.
    let on = cursor
        .filter(|_| crate::a11y::active())
        .and_then(|ix| options.get(ix))
        .map(|(_, label)| label.to_string());
    let button = crate::components::dropdown_button(id, label, label_font, open)
        .when_some(on, gpui::StatefulInteractiveElement::aria_value);
    // Hand the per-option actions to the keyboard handling: the open list's, and the closed
    // button's, whose arrow keys pick the neighbouring option as a Windows combo box does (#322).
    let appliers: std::rc::Rc<[Applier]> = options
        .iter()
        .map(|(value, _)| {
            let value = *value;
            // Enter on a greyed out one only closes the list.
            if greyed.contains(&value) {
                return std::rc::Rc::new(|_: &mut App| {}) as Applier;
            }
            let pick = pick.clone();
            std::rc::Rc::new(move |cx: &mut App| pick(value, cx)) as Applier
        })
        .collect();
    // Opens the list; `keyboard` when a key or a screen reader opened it (the cursor shows).
    let open_list = {
        let view = view.clone();
        let scroll = ui.list_scroll.clone();
        let appliers = std::rc::Rc::clone(&appliers);
        std::rc::Rc::new(move |keyboard: bool, cx: &mut App| {
            // A long list opens scrolled to the current choice.
            if long {
                scroll.scroll_to_item(at, gpui::ScrollStrategy::Center);
            }
            set_dropdown(
                &view,
                Some(Dropdown {
                    id,
                    cursor: at,
                    keyboard,
                    options: appliers.to_vec(),
                    popup: crate::popup::Single::new(),
                    at: None,
                }),
                cx,
            );
        })
    };
    let button = button
        .on_click({
            let open_list = std::rc::Rc::clone(&open_list);
            // Opened by Space or Enter: the keyboard cursor shows in the list.
            move |event: &ClickEvent, _, cx| open_list(event.is_keyboard(), cx)
        })
        .on_key_down({
            let open_list = std::rc::Rc::clone(&open_list);
            let appliers = std::rc::Rc::clone(&appliers);
            move |event: &gpui::KeyDownEvent, _, cx| {
                // An open list has its own keys (`DropdownUp` and the others).
                if open {
                    return;
                }
                if crate::components::dropdown::opens(&event.keystroke) {
                    cx.stop_propagation();
                    open_list(true, cx);
                    return;
                }
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let Some(to) = crate::components::dropdown::step(at, steps, key) else {
                    return;
                };
                cx.stop_propagation();
                if to != at
                    && let Some(apply) = appliers.get(to)
                {
                    apply(cx);
                }
            }
        })
        .a11y_on_expand({
            let view = view.clone();
            move |want, _, cx| {
                if want && !open {
                    open_list(true, cx);
                } else if !want && open {
                    set_dropdown(&view, None, cx);
                }
            }
        });
    // Where each button is, for its list to open under it.
    let buttons = std::rc::Rc::clone(&ui.buttons);
    let button = div()
        .relative()
        // The least a button is wide, held open by an empty line rather than its own minimum: in
        // a row with less room than that the button gives way too, its text cut.
        .child(div().w(dropdown_min_w()).max_w_full())
        .child(button.min_w_0())
        .child(
            canvas(
                move |bounds, _, _| {
                    buttons.borrow_mut().insert(id, bounds);
                },
                |_, (), _, _| {},
            )
            // Pinned to the corner: without insets an absolute child sits where it would flow,
            // here below the button, and the list opened a button's height too low.
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );
    if !open {
        return div().child(button).into_any_element();
    }
    let count = options.len();
    let rows: std::rc::Rc<Vec<(T, SharedString)>> = std::rc::Rc::new(
        options
            .iter()
            .map(|(value, label)| (*value, SharedString::from(label.to_string())))
            .collect(),
    );
    let row = {
        let view = view.clone();
        move |ix: usize| {
            let (value, label) = rows[ix].clone();
            let on = value == current || switched_on.contains(&value);
            let font = fonts.as_ref().and_then(|font| font(ix));
            let view = view.clone();
            let pick = pick.clone();
            crate::components::DropdownOption::new((id, ix), label.clone())
                .selector(format!("{id}-{ix}"))
                .selected(on)
                .disabled(greyed.contains(&value))
                .highlighted(cursor == Some(ix))
                .position(ix, count)
                .map(|row| match font {
                    // Font list: the name and a sample, both in that font.
                    Some(font) => row.content(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(theme::s_16())
                            .font_family(font)
                            .child(div().min_w_0().truncate().child(label))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::text_subtle())
                                    .child(t!("settings.font_sample").into_owned()),
                            ),
                    ),
                    None => row,
                })
                .on_click(move |_, _, cx| {
                    pick(value, cx);
                    set_dropdown(&view, None, cx);
                })
        }
    };
    let row = std::rc::Rc::new(row);
    let list_scroll = ui.list_scroll.clone();
    let list_scrollbar = std::rc::Rc::clone(&ui.list_scrollbar);
    // At least as wide as its button, like a Windows combo box, so the edges it is lined up with
    // match.
    let min_w = ui
        .buttons
        .borrow()
        .get(id)
        .map_or_else(dropdown_min_w, |b| b.size.width.max(dropdown_min_w()));
    // The list is drawn in a window of its own (`popup.rs`), under the button and past the
    // window's edge when it has to be; `SettingsPanel::sync_dropdown_popup` opens it.
    *ui.panel.borrow_mut() = Some(std::rc::Rc::new(move |_: &mut Window, _: &mut App| {
        let row = std::rc::Rc::clone(&row);
        let list = if long {
            // Only the rows in view are built, each in its own font.
            let height = (theme::h_ctl_md() * count as f32).min(dropdown_max_h() - theme::s_8());
            div()
                .relative()
                .w(font_list_w())
                .child(
                    uniform_list((id, usize::MAX - 3), count, move |range, _, _| {
                        range
                            // A row here is only as wide as its text by itself.
                            .map(|ix| div().w_full().child(row(ix)))
                            .collect::<Vec<_>>()
                    })
                    .track_scroll(&list_scroll)
                    .h(height),
                )
                // The same scrollbar as the other long lists, over the rows.
                .child(crate::scrollbar::scrollbar(
                    list_scroll.0.borrow().base_handle.clone(),
                    std::rc::Rc::clone(&list_scrollbar),
                ))
                .into_any_element()
        } else {
            // The switches after the alternatives are set apart by a line.
            let line = div().my(theme::s_4()).h(px(1.)).bg(theme::line());
            div()
                .flex()
                .flex_col()
                .children((0..steps).map(|ix| row(ix)))
                .when(steps < count, |d| d.child(line))
                .children((steps..count).map(|ix| row(ix)))
                .into_any_element()
        };
        crate::components::Dropdown::new((id, usize::MAX - 1), count)
            .scrolls(!long)
            // A short list is whole: one row out of sight looks like it isn't there.
            .when(long, |d| d.max_h(dropdown_max_h()))
            .min_w(min_w)
            .child(list)
            .into_any_element()
    }));
    div()
        .child(button)
        .child(scrim(id, ui.viewport, view))
        .into_any_element()
}

/// The invisible layer over the page while a dropdown or a row's menu is open: a click outside
/// the list only closes it.
pub(super) fn scrim(
    id: &'static str,
    viewport: gpui::Size<gpui::Pixels>,
    view: WeakEntity<SettingsPanel>,
) -> AnyElement {
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .id((id, usize::MAX))
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    set_dropdown(&view, None, cx);
                }),
        ),
    )
    .with_priority(1)
    .into_any_element()
}

/// Expandable card. The whole header (icon, name, description, current value, chevron) is clickable;
/// options appear below when expanded.
pub(in crate::workspace) fn expander(
    id: &'static str,
    icon: Icon,
    title: impl Into<SharedString>,
    desc: Cow<'static, str>,
    summary: AnyElement,
    open: bool,
    body: AnyElement,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    expander_spoken(id, icon, title, (desc, None), summary, open, body, cx)
}

/// [`expander`] whose current value a screen reader reads with the header, before the
/// description: a state, such as Updates' "Arke is up to date" (#322).
pub(in crate::workspace) fn expander_spoken(
    id: &'static str,
    icon: Icon,
    title: impl Into<SharedString>,
    (desc, spoken): (Cow<'static, str>, Option<String>),
    summary: AnyElement,
    open: bool,
    body: AnyElement,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let title: SharedString = title.into();
    let lit = search::note(&title, Some(&*desc));
    // The header is the control: after a reset the keyboard goes back to it.
    let reset = reset::take_reset(true);
    let said = match spoken {
        Some(value) => format!("{value}. {desc}"),
        None => desc.to_string(),
    };
    // Read from all over the header, as every row's words.
    let words = next_text_id().map(|id| crate::a11y::row_words(id, &title, Some(&said)));
    let card = div()
        .flex()
        .flex_col()
        .child(
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .a11y_lazy(gpui::Role::Button, || title.to_string())
                .a11y_node(move |node| node.set_description(said))
                .a11y_open_close(open, cx.entity().downgrade(), move |this, _, cx| {
                    this.toggle_card(id, cx);
                })
                .key_stop()
                .relative()
                .min_h(card_min_h())
                .px(theme::s_16())
                .py(theme::s_12())
                .flex()
                .items_center()
                .gap(theme::s_16())
                .cursor_pointer()
                .hover(|s| s.bg(theme::wash()))
                .children(words)
                .child(row_icon(icon, theme::text_muted()))
                .child(text_column(title, Some(plain_desc(desc))))
                .children(reset)
                .child(row_control(summary))
                .child(
                    svg()
                        .path(Icon::ChevronRight.path())
                        .flex_none()
                        .size(theme::icon_sm())
                        .text_color(theme::text_subtle())
                        .with_transformation(gpui::Transformation::rotate(gpui::radians(
                            if open {
                                -std::f32::consts::FRAC_PI_2
                            } else {
                                std::f32::consts::FRAC_PI_2
                            },
                        ))),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_card(id, cx))),
        )
        .when(open, |d| {
            d.child(
                div()
                    .border_t_1()
                    .border_color(theme::line())
                    .p(theme::s_16())
                    .child(body)
                    .with_animation((id, 0usize), anim(), |el, t| {
                        crate::motion::slide_in(el, t, 0., -ANIM_SLIDE)
                    }),
            )
        });
    search::light(card, lit)
}

/// A settings row's switch (the Switch component), a Tab stop, setting `toggle` when flipped.
pub(crate) fn switch(
    id: &'static str,
    on: bool,
    toggle: impl Fn(&mut Settings) + 'static,
) -> AnyElement {
    switch_with(id, on, toggle, (true, false))
}

/// [`switch`] that Tab doesn't stop at and a click doesn't focus, for a flyout over the folder:
/// the keys stay with the folder (the view options' tree switch). `claim`: read as focused, the
/// flyout having the keyboard on it (#322).
pub(crate) fn flyout_switch(
    id: &'static str,
    on: bool,
    toggle: impl Fn(&mut Settings) + 'static,
    claim: bool,
) -> AnyElement {
    switch_with(id, on, toggle, (false, claim))
}

/// `stop`: a Tab stop; `claim`: read as focused (see [`flyout_switch`]).
fn switch_with(
    id: &'static str,
    on: bool,
    toggle: impl Fn(&mut Settings) + 'static,
    (stop, claim): (bool, bool),
) -> AnyElement {
    crate::components::Switch::new(id, on)
        .when(stop, crate::components::Switch::key_stop)
        .claim(claim)
        .on_toggle(move |_, _, cx| set(cx, &toggle))
        .into_any_element()
}

pub(in crate::workspace) fn text_button(
    id: &'static str,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .in_row()
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

/// A section that only matters while `on`: otherwise dimmed, and a cover takes the clicks. The
/// wheel still goes through, so the page scrolls with the pointer over it.
pub(super) fn needs(on: bool, section: AnyElement) -> AnyElement {
    if on {
        return section;
    }
    div()
        .relative()
        .child(div().opacity(0.45).child(section))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .block_mouse_except_scroll()
                .cursor_default(),
        )
        .into_any_element()
}
