//! Sort flyout, opened from the Sort button beside the view switcher (#179). Like the Files app's
//! sort menu, in two columns. Sorting: the columns the list can be sorted by, the current one
//! checked, then Ascending and Descending, then where folders go (#309). Grouping (#402): not
//! grouped, by the sort's column, or by another column, and folders as a group of their own
//! (#995). Icons and Columns have no column headers, so this is how they are sorted; in Details it
//! is the same as the headers. The background menu's "Sort by" submenu offers the same choices,
//! with "Group by" as a submenu of it (`explorer/menu/build.rs`).
//!
//! A sort goes through [`Explorer::set_sort`], as a header click does: the list resorts and the
//! sort is remembered for the folder; so are where folders go and the grouping. The flyout stays
//! open, so a column and a direction can be picked in a row; clicking outside or Esc closes it. It
//! is only built while open. From the keyboard it works as `explorer/toolbar.rs` says (#322): the
//! arrows go down the sorting column, then down the grouping one.

use std::borrow::Cow;

use arke_core::{SortColumn, SortSpec};
use gpui::{
    AnyElement, ClickEvent, Context, ElementId, MouseButton, MouseDownEvent, Window, anchored,
    deferred, div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::Explorer;
use super::toolbar::{Choice, Mark, ToolbarStop as _};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::FolderOrder;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// The width of each of the flyout's two columns.
fn column_w() -> gpui::Pixels {
    crate::theme::scaled_px(220.)
}

/// Where folders can go, in the order Settings lists them.
const FOLDER_ORDERS: [FolderOrder; 3] = [
    FolderOrder::First,
    FolderOrder::AlwaysFirst,
    FolderOrder::Mixed,
];

/// Where folders can go, with their names as Settings gives them.
pub(super) fn folder_orders() -> [(FolderOrder, Cow<'static, str>); 3] {
    FOLDER_ORDERS.map(|order| {
        let label = match order {
            FolderOrder::First => t!("settings.folders_first"),
            FolderOrder::AlwaysFirst => t!("settings.folders_always_first"),
            FolderOrder::Mixed => t!("settings.folders_mixed"),
        };
        (order, label)
    })
}

/// Short stable name of a folder order, for test selectors.
const fn folder_order_key(order: FolderOrder) -> &'static str {
    match order {
        FolderOrder::First => "first",
        FolderOrder::AlwaysFirst => "always-first",
        FolderOrder::Mixed => "mixed",
    }
}

/// The columns offered, in the order of the Files app's menu and then the extra ones. Link target
/// has nothing to sort by (see `Col::sort_column`).
pub(super) const SORT_COLUMNS: [SortColumn; 8] = [
    SortColumn::Name,
    SortColumn::Modified,
    SortColumn::Type,
    SortColumn::Size,
    SortColumn::Created,
    SortColumn::Extension,
    SortColumn::Attributes,
    SortColumn::Dimensions,
];

/// The column's name, as its Details header shows it.
pub(super) fn column_label(column: SortColumn) -> Cow<'static, str> {
    match column {
        SortColumn::Name => t!("col.name"),
        SortColumn::Modified => t!("col.modified"),
        SortColumn::Type => t!("col.type"),
        SortColumn::Size => t!("col.size"),
        SortColumn::Created => t!("col.created"),
        SortColumn::Extension => t!("col.extension"),
        SortColumn::Attributes => crate::prefs::attributes_title(),
        SortColumn::Dimensions => t!("col.dimensions"),
    }
}

/// Short stable name, for test selectors.
const fn column_key(column: SortColumn) -> &'static str {
    match column {
        SortColumn::Name => "name",
        SortColumn::Modified => "modified",
        SortColumn::Type => "type",
        SortColumn::Size => "size",
        SortColumn::Created => "created",
        SortColumn::Extension => "extension",
        SortColumn::Attributes => "attributes",
        SortColumn::Dimensions => "dimensions",
    }
}

/// The flyout's choices in order: the `columns`, the directions and where folders go, then the
/// grouping.
pub(super) fn sort_choices(columns: &[SortColumn]) -> Vec<Choice> {
    columns
        .iter()
        .copied()
        .map(Choice::SortBy)
        .chain([Choice::SortOrder(true), Choice::SortOrder(false)])
        .chain(FOLDER_ORDERS.map(Choice::FolderOrder))
        .chain([Choice::GroupOff, Choice::GroupBy(None)])
        .chain(columns.iter().map(|column| Choice::GroupBy(Some(*column))))
        .chain([Choice::FoldersOwnGroup])
        .collect()
}

/// The sort flyout's own state: whether it is open and its fade out. Only this module changes
/// it; the toolbar and tests ask whether it is open.
pub(crate) struct SortOptions {
    open: bool,
    /// Just closed and fading out.
    closing: Option<crate::motion::Leaving<()>>,
}

impl SortOptions {
    pub(super) const fn new() -> Self {
        Self {
            open: false,
            closing: None,
        }
    }

    /// The flyout is open.
    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }
}

impl Explorer {
    /// The columns this folder can be sorted and grouped by, in the order of [`SORT_COLUMNS`].
    /// A server lists no created time and no picture sizes (reading those would download every
    /// picture), so there they are left out of the flyout, the menus and the headers.
    pub(crate) fn sort_columns(&self) -> Vec<SortColumn> {
        SORT_COLUMNS
            .into_iter()
            .filter(|column| self.sort_offered(*column))
            .collect()
    }

    /// Whether the folder can be sorted by `column` (see [`Self::sort_columns`]).
    pub(super) fn sort_offered(&self, column: SortColumn) -> bool {
        !(self.on_remote() && matches!(column, SortColumn::Created | SortColumn::Dimensions))
    }

    /// Opens or closes the flyout from the keyboard or a screen reader: open, it takes the focus
    /// on the column sorted by.
    fn toggle_sort_options_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sort_options(cx);
        let at = self
            .sort_columns()
            .iter()
            .position(|c| *c == self.sort.column)
            .unwrap_or(0);
        self.flyout_by_key(self.sort_options.open, at, "sort-options", window, cx);
    }

    /// Opens or closes the flyout.
    pub(super) fn toggle_sort_options(&mut self, cx: &mut Context<Self>) {
        if !self.close_sort_options(cx) {
            // One flyout at a time.
            self.close_view_options(cx);
            self.sort_options.open = true;
            self.sort_options.closing = None;
            cx.notify();
        }
    }

    /// Closes the flyout (it fades out); returns whether it was open (Esc).
    pub(super) fn close_sort_options(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.sort_options.open) {
            return false;
        }
        crate::motion::Leaving::start(self, (), |this| &mut this.sort_options.closing, cx);
        cx.notify();
        true
    }

    /// A column picked in the flyout or the background menu: a plain click on its header (it
    /// starts in its own direction, further keys are dropped). The column already sorted by keeps
    /// its direction, which Ascending and Descending set.
    pub(super) fn pick_sort_column(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        if self.sort.column == column {
            return;
        }
        let sort = self.sort.toggled(column);
        self.set_sort(sort, cx);
    }

    /// Ascending or Descending picked: the primary key turns that way; any further keys stay, as
    /// with Shift+click on the primary header.
    pub(super) fn pick_sort_direction(&mut self, ascending: bool, cx: &mut Context<Self>) {
        if self.sort.ascending == ascending {
            return;
        }
        let sort = SortSpec {
            ascending,
            ..self.sort
        };
        self.set_sort(sort, cx);
    }

    /// The Sort button with the open flyout under it. Beside the sort icon, a small arrow shows
    /// the direction, as in the column headers.
    pub(super) fn render_sort_options(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.sort_options.open;
        // Up for ascending, as the header's arrow.
        let turn = if self.sort.ascending {
            -std::f32::consts::FRAC_PI_2
        } else {
            std::f32::consts::FRAC_PI_2
        };
        let arrow = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .flex_none()
            .text_color(if open {
                theme::text()
            } else {
                theme::text_subtle()
            })
            .with_transformation(gpui::Transformation::rotate(gpui::radians(turn)));
        let button = div()
            .id("sort-options")
            .debug_selector(|| "sort-options".to_owned())
            .a11y_button(t!("view.sort"))
            .a11y_open_close(open, cx.entity().downgrade(), |this, window, cx| {
                this.toggle_sort_options_by_key(window, cx);
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(theme::s_2())
            .h(theme::h_ctl_sm())
            .px(theme::s_6())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::wash_strong()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            .child(
                svg()
                    .path(Icon::Sort.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(if open {
                        theme::text()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .child(arrow)
            // Opens on press, like a menu; the scrim closes it again.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle_sort_options(cx);
                    this.flyout_return("sort-options", window, cx);
                }),
            )
            .toolbar_menu("sort-options", {
                let this = cx.entity().downgrade();
                move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle_sort_options_by_key(window, cx));
                }
            })
            .when(!open, |d| d.tooltip_below(t!("view.sort")));
        let mut root = div().relative().flex_none().child(button);
        if open {
            let viewport = window.viewport_size();
            let scrim = deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("sort-options-scrim")
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.close_sort_options(cx);
                                this.flyout_return("sort-options", window, cx);
                            }),
                        ),
                ),
            )
            .with_priority(1);
            let panel = crate::motion::appear(
                div().child(self.sort_options_panel(window, cx)),
                "sort-options-appear",
                0.,
                -crate::motion::NUDGE,
            );
            root = root.child(scrim).child(Self::view_options_flyout(panel));
        } else if let Some(ghost) = &self.sort_options.closing {
            let panel = crate::motion::leave(
                div().child(self.sort_options_panel(window, cx)),
                ghost.id("sort-options-leave"),
                0.,
                -crate::motion::NUDGE,
            );
            root = root.child(Self::view_options_flyout(panel));
        }
        root.into_any_element()
    }

    fn sort_options_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let sort = self.sort;
        let offered = self.sort_columns();
        let choices = sort_choices(&offered);
        let mark =
            |choice: Choice| self.flyout_mark(choices.iter().position(|c| *c == choice), window);
        let columns: Vec<AnyElement> = offered
            .iter()
            .copied()
            .map(|column| {
                choice_row(
                    ("sort-by", column as usize).into(),
                    format!("sort-by-{}", column_key(column)),
                    column_label(column),
                    (sort.column == column, mark(Choice::SortBy(column))),
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.pick_sort_column(column, cx);
                    }),
                )
                .into_any_element()
            })
            .collect();
        let directions: Vec<AnyElement> = [true, false]
            .into_iter()
            .map(|ascending| {
                let (key, label) = if ascending {
                    ("ascending", t!("settings.ascending"))
                } else {
                    ("descending", t!("settings.descending"))
                };
                choice_row(
                    ("sort-order", usize::from(ascending)).into(),
                    format!("sort-{key}"),
                    label,
                    (
                        sort.ascending == ascending,
                        mark(Choice::SortOrder(ascending)),
                    ),
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.pick_sort_direction(ascending, cx);
                    }),
                )
                .into_any_element()
            })
            .collect();
        let order = self.folder_order();
        let folders: Vec<AnyElement> = folder_orders()
            .into_iter()
            .map(|(value, label)| {
                choice_row(
                    ("folder-order", value as usize).into(),
                    format!("folder-order-{}", folder_order_key(value)),
                    label,
                    (order == value, mark(Choice::FolderOrder(value))),
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.pick_folder_order(value, cx);
                    }),
                )
                .into_any_element()
            })
            .collect();
        let sorting = div()
            .w(column_w())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .child(super::viewopts::section_label(t!("settings.sort_by")))
            .children(columns)
            .child(separator())
            .children(directions)
            .child(separator())
            .child(super::viewopts::section_label(t!("settings.folders")))
            .children(folders);
        div()
            .id("sort-options-panel")
            .a11y(gpui::Role::Dialog, t!("view.sort"))
            .map(|d| self.flyout_keys(self.sort_options.open, d, window, cx))
            .occlude()
            .p(theme::s_8())
            .flex()
            .gap(theme::s_8())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(sorting)
            .child(div().w(px(1.)).flex_none().bg(theme::line()))
            .child(self.grouping_column(&mark, cx))
    }

    /// The flyout's grouping column (#402): not grouped, by the sort's column or another one, and
    /// folders as a group of their own (#995).
    fn grouping_column(
        &self,
        mark: &dyn Fn(Choice) -> Mark,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let grouping = self.group_choice();
        let mut rows: Vec<AnyElement> = vec![
            choice_row(
                "group-off".into(),
                "group-off".to_owned(),
                t!("menu.group_none"),
                (!grouping.on, mark(Choice::GroupOff)),
                cx.listener(|this, _: &ClickEvent, _, cx| this.pick_group_off(cx)),
            )
            .into_any_element(),
            choice_row(
                "group-by-sort".into(),
                "group-by-sort".to_owned(),
                t!("menu.group_same_as_sort"),
                (
                    grouping.on && grouping.by.is_none(),
                    mark(Choice::GroupBy(None)),
                ),
                cx.listener(|this, _: &ClickEvent, _, cx| this.pick_group_by(None, cx)),
            )
            .into_any_element(),
            separator().into_any_element(),
        ];
        rows.extend(self.sort_columns().into_iter().map(|column| {
            choice_row(
                ("group-by", column as usize).into(),
                format!("group-by-{}", column_key(column)),
                column_label(column),
                (
                    grouping.on && grouping.by == Some(column),
                    mark(Choice::GroupBy(Some(column))),
                ),
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.pick_group_by(Some(column), cx);
                }),
            )
            .into_any_element()
        }));
        // On or off, not one of a group of choices.
        let own = flyout_row(
            (
                "folders-own-group".into(),
                "folders-own-group".to_owned(),
                gpui::Role::CheckBox,
            ),
            t!("menu.folders_own_group"),
            (grouping.folders_own, mark(Choice::FoldersOwnGroup)),
            cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_folders_own_group(cx)),
        );
        div()
            .w(column_w())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .child(super::viewopts::section_label(t!("menu.group_by")))
            .children(rows)
            .child(separator())
            .child(own)
    }
}

/// A hairline between the flyout's sections.
fn separator() -> gpui::Div {
    div().my(theme::s_4()).h(px(1.)).bg(theme::line())
}

/// One choice in the flyout: a check when it is the current one, then its name; `(claim, ring)`:
/// the keyboard is on it (see `explorer/toolbar.rs`). Read as one of a group of choices.
fn choice_row(
    id: ElementId,
    selector: String,
    label: Cow<'static, str>,
    state: (bool, Mark),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    flyout_row(
        (id, selector, gpui::Role::RadioButton),
        label,
        state,
        on_click,
    )
}

/// A row of the flyout read as `role`, checked or not: [`choice_row`]'s look.
fn flyout_row(
    (id, selector, role): (ElementId, String, gpui::Role),
    label: Cow<'static, str>,
    (checked, (claim, ring)): (bool, Mark),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into_owned();
    div()
        .id(id)
        .debug_selector(move || selector)
        .a11y(role, label.clone())
        .aria_toggled(crate::a11y::toggled(checked))
        .when(
            claim,
            gpui::StatefulInteractiveElement::aria_active_descendant,
        )
        .when(ring, |d| d.shadow(crate::theme::focus_ring()))
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_8())
        // A menu row's height and corners: the flyout's choices are rows of a short list.
        .h(theme::h_ctl_md())
        .px(theme::s_8())
        .rounded(theme::r_8())
        .cursor_pointer()
        .hover(|s| s.bg(theme::wash()))
        .child(
            svg()
                .path(Icon::Check.path())
                .flex_none()
                .size(theme::icon())
                .text_color(if checked {
                    theme::signal()
                } else {
                    theme::clear()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(checked, |d| d.font_weight(theme::FW_STRONG))
                .child(label),
        )
        .on_click(on_click)
}
