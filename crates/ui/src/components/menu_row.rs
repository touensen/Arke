// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A row of a popup or context menu: a mark (icon or check), the label, a detail, the shortcut
//! and a submenu arrow.

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, SharedString, Stateful, StyleRefinement,
    Transformation, Window, div, prelude::*, radians, svg,
};

use super::ClickHandler;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;

/// What a row runs when the pointer enters (`true`) or leaves it.
type HoverHandler = Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>;

/// A menu row, as the file list's context menu and the sidebar's menus draw them: rounded, inset
/// from the menu's edges, a wash under the pointer and a stronger one on the row the arrow keys
/// are on and while pressed. A disabled row is grey throughout, its mark and shortcut too.
///
/// Screen readers read it as a menu item named `label`, greyed out when disabled, with its check
/// state and shortcut. Children given with `.child(...)` go after the shortcut (a row's pin
/// button).
#[derive(IntoElement)]
#[must_use]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent parts a row may draw, each set by its own builder"
)]
pub struct MenuRow {
    id: ElementId,
    label: SharedString,
    label_element: Option<AnyElement>,
    icon: Option<Icon>,
    icon_element: Option<AnyElement>,
    marks: bool,
    checked: bool,
    bold: bool,
    danger: bool,
    disabled: bool,
    highlighted: bool,
    detail: Option<SharedString>,
    shortcut: Option<SharedString>,
    submenu: Option<bool>,
    selector: Option<String>,
    on_click: Option<ClickHandler>,
    on_hover: Option<HoverHandler>,
    trailing: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl MenuRow {
    /// A row reading `label`. `id` is also the debug selector tests find it by.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            label_element: None,
            icon: None,
            icon_element: None,
            marks: true,
            checked: false,
            bold: false,
            danger: false,
            disabled: false,
            highlighted: false,
            detail: None,
            shortcut: None,
            submenu: None,
            selector: None,
            on_click: None,
            on_hover: None,
            trailing: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// The label as drawn, when it is more than its text (a label with its access key
    /// underlined); `label` stays its name for screen readers.
    pub fn label_element(mut self, label: impl IntoElement) -> Self {
        self.label_element = Some(label.into_any_element());
        self
    }

    /// The command's icon in the mark column, muted.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A picture in the mark column instead (a program's icon, a folder).
    pub fn icon_element(mut self, icon: impl IntoElement) -> Self {
        self.icon_element = Some(icon.into_any_element());
        self
    }

    /// Whether the menu draws a mark column. On by default; a menu where no row has an icon or a
    /// check leaves it out, so the labels start at the edge.
    pub fn marks(mut self, marks: bool) -> Self {
        self.marks = marks;
        self
    }

    /// A check in the mark column (in place of its icon), and read as checked.
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// The label in bold: the default command, the current folder.
    pub fn bold(mut self, bold: bool) -> Self {
        self.bold = bold;
        self
    }

    /// The label in the danger color (Delete permanently).
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// Greyed out and inert: no hover, no click, and read as unavailable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// The row the arrow keys are on: the strong wash, and read as focused while its menu has
    /// the keyboard.
    pub fn highlighted(mut self, highlighted: bool) -> Self {
        self.highlighted = highlighted;
        self
    }

    /// Muted text after the label (where a history folder is), cut short when long.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The keyboard shortcut, at the end of the row and told to screen readers.
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// The row opens a submenu: an arrow at its end, pointing left when the submenu opens to the
    /// left (`opens_left`).
    pub fn submenu(mut self, opens_left: bool) -> Self {
        self.submenu = Some(opens_left);
        self
    }

    /// The debug selector tests find it by, when it isn't the id.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// What a click runs (a popup's rows use [`crate::popup::listener_in`], to run it in the
    /// window that owns the menu).
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// What the pointer entering (`true`) or leaving the row runs (moving the highlight, opening
    /// a submenu after a pause).
    pub fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(handler));
        self
    }

    /// The row as the `div` it draws, for what the app adds itself (where its submenu opens, the
    /// screen reader's open and close). A click handler added to it runs even while disabled.
    pub fn into_div(self) -> Stateful<Div> {
        let Self {
            id,
            label,
            label_element,
            icon,
            icon_element,
            marks,
            checked,
            bold,
            danger,
            disabled,
            highlighted,
            detail,
            shortcut,
            submenu,
            selector,
            on_click,
            on_hover,
            trailing,
            refine,
        } = self;
        let enabled = !disabled;
        let selector = selector.unwrap_or_else(|| id.to_string());
        let mark_column = marks.then(|| mark(checked, icon, icon_element, enabled));
        let has_detail = detail.is_some();
        let mut el = div()
            .id(id)
            .debug_selector(move || selector)
            .a11y_menu_item(label.clone(), enabled, checked, highlighted)
            .when_some(
                shortcut.clone(),
                StatefulInteractiveElement::aria_keyshortcuts,
            )
            .h(theme::h_ctl_md())
            .mx(theme::menu_inset())
            .px(theme::s_8())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            // A disabled row is grey even when it would delete: it can't.
            .when(disabled, |d| d.text_color(theme::text_disabled()))
            .when(danger && enabled, |d| d.text_color(theme::danger()))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .when(highlighted, |d| d.bg(theme::wash_strong()))
                    .hover(|s| s.bg(theme::wash()))
                    .active(|s| s.bg(theme::wash_strong()))
                    .when_some(on_click, |d, handler| {
                        d.on_click(move |event, window, cx| handler(event, window, cx))
                    })
            })
            .when_some(on_hover, |d, handler| {
                d.on_hover(move |hovered, window, cx| handler(hovered, window, cx))
            })
            .children(mark_column)
            .child(
                div()
                    // With a detail after it, the label keeps its width and the detail is cut.
                    .when(has_detail, Styled::flex_none)
                    .when(!has_detail, |d| d.flex_1().min_w_0().truncate())
                    .when(bold, |d| d.font_weight(theme::FW_STRONG))
                    .map(|d| match label_element {
                        Some(label) => d.child(label),
                        None => d.child(label),
                    }),
            )
            .children(detail.map(|detail| detail_text(detail, enabled)))
            .children(shortcut.map(|shortcut| shortcut_text(shortcut, enabled)))
            .children(trailing)
            .children(submenu.map(|left| submenu_arrow(left, enabled)));
        el.style().refine(&refine);
        el
    }
}

/// The mark column: a check, or the row's icon.
fn mark(checked: bool, icon: Option<Icon>, icon_element: Option<AnyElement>, enabled: bool) -> Div {
    let glyph = move |icon: Icon| mark_glyph(icon, enabled);
    div()
        .size(theme::icon())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .map(|d| {
            if checked {
                d.child(glyph(Icon::Check))
            } else {
                d.children(icon_element).children(icon.map(glyph))
            }
        })
}

/// A quieter part of a row (its mark, detail, shortcut and arrow) in `color`, or grey with the
/// rest of a disabled row.
fn quieter(color: gpui::Rgba, enabled: bool) -> gpui::Rgba {
    if enabled {
        color
    } else {
        theme::text_disabled()
    }
}

/// An icon in the mark column.
fn mark_glyph(icon: Icon, enabled: bool) -> gpui::Svg {
    svg()
        .path(icon.path())
        .size(theme::icon())
        .text_color(quieter(theme::text_muted(), enabled))
}

fn detail_text(detail: SharedString, enabled: bool) -> Div {
    div()
        .min_w_0()
        .max_w(theme::width_for_text(320.))
        .truncate()
        .text_size(theme::fs_12())
        .text_color(quieter(theme::text_muted(), enabled))
        .child(detail)
}

fn shortcut_text(shortcut: SharedString, enabled: bool) -> Div {
    div()
        .flex_none()
        .pl(theme::s_16())
        .text_size(theme::fs_12())
        .text_color(quieter(theme::text_subtle(), enabled))
        .child(shortcut)
}

/// The arrow of a row that opens a submenu, pointing left when it opens to the left.
fn submenu_arrow(left: bool, enabled: bool) -> gpui::Svg {
    svg()
        .path(Icon::ChevronRight.path())
        .size(theme::icon())
        .flex_none()
        .text_color(quieter(theme::text_subtle(), enabled))
        .when(left, |s| {
            s.with_transformation(Transformation::rotate(radians(std::f32::consts::PI)))
        })
}

impl Styled for MenuRow {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for MenuRow {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.trailing.extend(elements);
    }
}

impl RenderOnce for MenuRow {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.into_div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, aria, click, open};

    fn counted(count: &Count, disabled: bool) -> impl Fn() -> AnyElement + 'static {
        let count = count.clone();
        move || {
            let count = count.clone();
            MenuRow::new("copy", "Copy")
                .icon(Icon::Copy)
                .shortcut("Ctrl+C")
                .disabled(disabled)
                .on_click(move |_, _, _| count.hit())
                .into_any_element()
        }
    }

    #[gpui::test]
    fn a_click_runs_the_command(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, false));
        click(cx, "copy");
        assert_eq!(count.get(), 1);
    }

    #[gpui::test]
    fn a_disabled_row_ignores_clicks(cx: &mut TestAppContext) {
        let count = Count::default();
        let cx = open(cx, counted(&count, true));
        click(cx, "copy");
        assert_eq!(count.get(), 0);
    }

    #[gpui::test]
    fn screen_readers_read_a_menu_item_with_its_check_and_shortcut(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            MenuRow::new("hidden", "Hidden items")
                .checked(true)
                .shortcut("Ctrl+H")
                .into_any_element()
        });
        let aria = aria(cx, "Hidden items");
        assert!(aria.contains("\"role\": \"MenuItem\""), "{aria}");
        assert!(aria.contains("\"toggled\": \"True\""), "{aria}");
        assert!(aria.contains("\"keyboard_shortcut\": \"Ctrl+H\""), "{aria}");
    }
}
