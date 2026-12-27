// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The cards (General, Times, Attributes, where the space goes) and the rows and controls
//! they are built from.

use arke_core::dirsize::Category;
use arke_core::filetype::FileKind;
use arke_core::format::format_size;
use gpui::{
    AnyElement, App, ClickEvent, Context, SharedString, Window, div, prelude::*, px, relative, svg,
};
use rust_i18n::t;

use super::{Counting, Drive, EST_GAP, EST_HEADING, HashState, Properties, Tri};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{CheckState, Checkbox};
use crate::keynav::KeyStop as _;
use crate::shell::{ATTR_HIDDEN, ATTR_READONLY};
use crate::theme;

/// Width of the labels in the rows.
const LABEL_W: gpui::Pixels = px(100.);

/// A row of a card, with the height it is drawn at (to size the window).
struct CardRow {
    element: AnyElement,
    height: f32,
}

const ROW_H: f32 = 42.;

/// The row layout of every card: label on the left, the value (and what goes with it) after it.
fn field(label: String, value: AnyElement, height: f32) -> CardRow {
    // What's on the right is read with the row's label ("Size, 3 B"; "Location, C:\...").
    let a11y = crate::a11y::active();
    CardRow {
        element: div()
            .min_h(px(ROW_H))
            .px(theme::s_16())
            .py(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_16())
            .when(a11y, |d| {
                d.child(crate::a11y::label_scope(label.clone().into()))
            })
            .child(
                div()
                    .w(LABEL_W)
                    .flex_none()
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(value))
            .when(a11y, |d| d.child(crate::a11y::end_label_scope()))
            .into_any_element(),
        height: height.max(ROW_H),
    }
}

/// A row with a single control (a check box), no label column.
fn wide(element: AnyElement, height: f32) -> CardRow {
    CardRow {
        element: div()
            .min_h(px(ROW_H))
            .px(theme::s_16())
            .py(theme::s_8())
            .flex()
            .items_center()
            .child(element)
            .into_any_element(),
        height: height.max(ROW_H),
    }
}

fn text_value(id: &'static str, text: impl Into<SharedString>) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_row_text(text.clone())
        .min_w_0()
        .text_size(theme::fs_13())
        .text_color(theme::text())
        .child(text)
        .into_any_element()
}

fn problem_text(id: &'static str, text: &str) -> CardRow {
    CardRow {
        element: div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_live(gpui::Role::Alert, text.to_owned())
            .px(theme::s_16())
            .py(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::danger())
            .child(text.to_owned())
            .into_any_element(),
        height: 32.,
    }
}

/// A card like the settings page's: icon and title above, a box of rows below, a line between
/// the rows. Returns the card and its height.
fn card(icon: Icon, title: String, rows: Vec<CardRow>) -> (AnyElement, f32) {
    let height = EST_HEADING + rows.iter().map(|r| r.height).sum::<f32>() + EST_GAP;
    let element = div()
        .flex()
        .flex_col()
        .child(
            div()
                .pt(theme::s_4())
                .pb(theme::s_8())
                .px(theme::s_4())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    svg()
                        .path(icon.path())
                        .flex_none()
                        .size(theme::icon())
                        .text_color(theme::text_muted()),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .font_weight(theme::FW_STRONG)
                        .text_color(theme::text_muted())
                        .child(title),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(theme::r_8())
                .bg(theme::card())
                .border_1()
                .border_color(theme::line())
                .overflow_hidden()
                .children(rows.into_iter().enumerate().map(|(ix, row)| {
                    div()
                        .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
                        .child(row.element)
                })),
        )
        .into_any_element();
    (element, height)
}

/// A text button, like the settings page's.
pub(super) fn button(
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

/// [`button`] on the focus handle `focus`, which the control drawn in its place next keeps: the
/// keyboard stays on the row when the button is swapped for another (#795).
fn button_on(
    id: &'static str,
    label: impl std::fmt::Display,
    focus: &gpui::FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .in_row()
        .key_stop()
        .track_focus(focus)
        .on_click(on_click)
        .into_any_element()
}

/// A link-like click target (accent text), on the focus handle `focus` when given (see
/// [`button_on`]).
fn link(
    id: &'static str,
    text: impl Into<SharedString>,
    focus: Option<&gpui::FocusHandle>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_row_button(text.clone())
        .key_stop()
        .when_some(focus, |d, focus| {
            d.track_focus(&focus.clone().tab_stop(true))
        })
        .flex_none()
        .cursor_pointer()
        .text_size(theme::fs_12())
        .text_color(theme::signal())
        .hover(gpui::Styled::underline)
        .child(text)
        .on_click(on_click)
        .into_any_element()
}

/// A check box row of the Attributes card: a Tab stop of the window, toggled by Space (and by
/// Enter, as every check box in Arke), read as a check box with its state, mixed included (#795).
fn check_row(
    id: &'static str,
    label: String,
    state: Tri,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let state = match state {
        Tri::Off => CheckState::Unchecked,
        Tri::Mixed => CheckState::Mixed,
        Tri::On => CheckState::Checked,
    };
    Checkbox::new(id, label.clone(), state)
        .key_stop()
        .on_toggle(on_toggle)
        .child(
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text())
                .child(label),
        )
        .into_any_element()
}

/// The color of a category in the space bar: the color its kind of file has in the list.
fn category_color(category: Category) -> gpui::Rgba {
    let kind = match category {
        Category::Code => FileKind::Code,
        Category::Video => FileKind::Video,
        Category::Images => FileKind::Image,
        Category::Documents => FileKind::Document,
        Category::Audio => FileKind::Audio,
        Category::Archives => FileKind::Archive,
        Category::Other => return theme::text_subtle(),
    };
    theme::kind_color(kind)
}

fn category_name(category: Category) -> String {
    match category {
        Category::Code => t!("props.cat_code"),
        Category::Video => t!("props.cat_video"),
        Category::Images => t!("props.cat_images"),
        Category::Documents => t!("props.cat_documents"),
        Category::Audio => t!("props.cat_audio"),
        Category::Archives => t!("props.cat_archives"),
        Category::Other => t!("props.cat_other"),
    }
    .into_owned()
}

impl Properties {
    pub(super) fn general_card(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        let mut rows = Vec::new();
        for info in self.info_rows().into_iter().filter(|r| !r.time) {
            let id = info.id;
            let stoppable = info.stoppable;
            let value: AnyElement = match info.link {
                Some(path) => div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .a11y_row_button(info.value.clone().into())
                    .key_stop()
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .text_size(theme::fs_13())
                    .text_color(theme::signal())
                    .hover(gpui::Styled::underline)
                    .child(info.value)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        Self::reveal(&path, cx);
                    }))
                    .into_any_element(),
                None => text_value(id, info.value),
            };
            let value = div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(value)
                .when(stoppable, |d| {
                    d.child(link(
                        "props-stop",
                        t!("props.stop").to_string(),
                        None,
                        // Stop goes once pressed: the keyboard stays in the window (#795).
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            this.stop_counting(cx);
                        }),
                    ))
                })
                .into_any_element();
            rows.push(field(info.label, value, ROW_H));
        }
        if let Some(drive) = self.loaded.as_ref().and_then(|l| l.drive.clone()) {
            rows.extend(Self::drive_rows(&drive));
        }
        if let Some(row) = self.opens_with_row(cx) {
            rows.push(row);
            if let Some(e) = self.app_error.as_ref() {
                rows.push(problem_text("props-app-error", e));
            }
        }
        if let Some(row) = self.sharing_row(cx) {
            rows.push(row);
            if let Some(e) = self.share_error.as_ref() {
                rows.push(problem_text("props-share-error", e));
            }
        }
        if let Some(target) = self.loaded.as_ref().and_then(|l| l.target.clone()) {
            rows.push(Self::target_row(
                "props-target",
                t!("props.shortcut_target").into_owned(),
                target,
                cx,
            ));
        }
        // A symbolic link's or junction's target is here too, not only behind "Windows
        // properties".
        if let Some(target) = self.loaded.as_ref().and_then(|l| l.link_target.clone()) {
            rows.push(Self::target_row(
                "props-link-target",
                t!("col.link_target").into_owned(),
                target,
                cx,
            ));
        }
        card(Icon::Info, t!("props.general").into_owned(), rows)
    }

    /// A row naming where an item points; clicking it shows that place in a window.
    fn target_row(
        id: &'static str,
        label: String,
        target: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> CardRow {
        let shown = target.display().to_string();
        field(
            label,
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .a11y_row_button(shown.clone().into())
                .key_stop()
                .cursor_pointer()
                .text_size(theme::fs_13())
                .text_color(theme::signal())
                .hover(gpui::Styled::underline)
                .child(shown)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    Self::reveal(&target, cx);
                }))
                .into_any_element(),
            ROW_H + 8.,
        )
    }

    fn drive_rows(drive: &Drive) -> Vec<CardRow> {
        let used = drive.total.saturating_sub(drive.free);
        let fraction = if drive.total == 0 {
            0.
        } else {
            (used as f32 / drive.total as f32).clamp(0., 1.)
        };
        let bar = div()
            .id("props-capacity")
            .debug_selector(|| "props-capacity".to_owned())
            .h(px(10.))
            .w_full()
            .rounded(theme::R_FULL)
            .bg(theme::wash_strong())
            .overflow_hidden()
            .child(
                div()
                    .id("props-capacity-used")
                    .debug_selector(|| "props-capacity-used".to_owned())
                    .h_full()
                    .w(relative(fraction))
                    .rounded(theme::R_FULL)
                    .bg(theme::signal()),
            )
            .into_any_element();
        let mut rows = vec![wide(bar, ROW_H)];
        // An id each: a screen reader keeps one node per id, so a shared one dropped two rows.
        for (id, label, bytes) in [
            ("props-drive-used", t!("props.used"), used),
            ("props-drive-free", t!("props.free"), drive.free),
            ("props-drive-total", t!("props.capacity"), drive.total),
        ] {
            rows.push(field(
                label.into_owned(),
                text_value(id, Self::size_text(bytes)),
                ROW_H,
            ));
        }
        if !drive.file_system.is_empty() {
            rows.push(field(
                t!("props.file_system").into_owned(),
                text_value("props-file-system", drive.file_system.clone()),
                ROW_H,
            ));
        }
        rows
    }

    fn opens_with_row(&self, cx: &mut Context<Self>) -> Option<CardRow> {
        self.single()
            .filter(|r| !r.entry.is_dir_like() && !self.is_archived())?;
        let app = self
            .loaded
            .as_ref()
            .and_then(|l| l.app.clone())
            .unwrap_or_else(|| t!("props.no_app").into_owned());
        Some(field(
            t!("props.opens_with").into_owned(),
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    div()
                        .id("props-app")
                        .debug_selector(|| "props-app".to_owned())
                        .a11y_row_text(app.clone().into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .child(app),
                )
                // Only where the system has a chooser to change the default app with.
                .children(self.services.shell.sets_default_app().then(|| {
                    button(
                        "props-change-app",
                        t!("props.change"),
                        cx.listener(|this, _: &ClickEvent, window, _| {
                            this.change_default_app(window);
                        }),
                    )
                }))
                .into_any_element(),
            ROW_H + 4.,
        ))
    }

    /// A folder of this computer's: whether it is shared on the network, and Windows' window for
    /// choosing with whom (#2141).
    fn sharing_row(&self, cx: &mut Context<Self>) -> Option<CardRow> {
        let shared = self.loaded.as_ref().and_then(|l| l.shared)?;
        let text = if shared {
            t!("props.shared")
        } else {
            t!("props.not_shared")
        };
        Some(field(
            t!("props.network_sharing").into_owned(),
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(text_value("props-shared", text.into_owned()))
                .child(button(
                    "props-share",
                    t!("props.share"),
                    cx.listener(|this, _: &ClickEvent, window, _| this.share_on_network(window)),
                ))
                .into_any_element(),
            ROW_H + 4.,
        ))
    }

    pub(super) fn time_card(&self) -> Option<(AnyElement, f32)> {
        let rows: Vec<CardRow> = self
            .info_rows()
            .into_iter()
            .filter(|r| r.time)
            .map(|r| field(r.label, text_value(r.id, r.value), ROW_H))
            .collect();
        (!rows.is_empty()).then(|| card(Icon::Clock, t!("props.times").into_owned(), rows))
    }

    fn attribute_row(
        &self,
        id: &'static str,
        label: String,
        bit: u32,
        cx: &mut Context<Self>,
    ) -> CardRow {
        let this = cx.entity().downgrade();
        wide(
            check_row(id, label, self.attribute(bit), move |_, _, cx| {
                let _ = this.update(cx, |this, cx| this.toggle_attribute(bit, cx));
            }),
            ROW_H,
        )
    }

    fn checksum_row(&self, cx: &mut Context<Self>) -> Option<CardRow> {
        self.single()
            .filter(|r| !r.entry.is_dir_like() && !r.entry.is_cloud_placeholder())?;
        // Calculate, Cancel and Copy take turns on one focus handle, so the keyboard stays on the
        // row as one replaces the other (#795).
        let focus = &self.hash_focus;
        let value: AnyElement = match &self.hash {
            HashState::Idle => button_on(
                "props-hash",
                t!("props.hash_calculate"),
                focus,
                cx.listener(|this, _: &ClickEvent, _, cx| this.start_hash(cx)),
            ),
            HashState::Running(percent) => div()
                .flex()
                .items_center()
                .gap(theme::s_12())
                .child(text_value("props-hash-progress", format!("{percent}%")))
                .child(link(
                    "props-hash-cancel",
                    t!("props.cancel").to_string(),
                    Some(focus),
                    cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_hash(cx)),
                ))
                .into_any_element(),
            HashState::Done(hex) => {
                let copy = hex.clone();
                let (a, b) = hex.split_at(hex.len() / 2);
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .id("props-hash-value")
                            .debug_selector(|| "props-hash-value".to_owned())
                            .a11y_row_text(hex.clone().into())
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::fs_12())
                            .text_color(theme::text())
                            .child(format!("{a}\n{b}")),
                    )
                    .child(button_on(
                        "props-hash-copy",
                        t!("props.hash_copy"),
                        focus,
                        cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.copy_text(copy.clone());
                        }),
                    ))
                    .into_any_element()
            }
            HashState::Failed(error) => text_value("props-hash-error", error.clone()),
        };
        let height = if matches!(self.hash, HashState::Done(_)) {
            ROW_H + 24.
        } else {
            ROW_H
        };
        Some(field("SHA-256".to_owned(), value, height))
    }

    pub(super) fn security_card(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        let mut rows = vec![
            self.attribute_row(
                "props-readonly",
                t!("props.read_only").into_owned(),
                ATTR_READONLY,
                cx,
            ),
            self.attribute_row(
                "props-hidden",
                t!("props.hidden").into_owned(),
                ATTR_HIDDEN,
                cx,
            ),
        ];
        if self.any_folder() && !self.is_drive() {
            let state = if self.recursive { Tri::On } else { Tri::Off };
            let this = cx.entity().downgrade();
            rows.push(wide(
                check_row(
                    "props-recursive",
                    t!("props.apply_inside").to_string(),
                    state,
                    move |want, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.recursive = want;
                            cx.notify();
                        });
                    },
                ),
                ROW_H,
            ));
        }
        if let Some(e) = self.attr_error.as_ref() {
            rows.push(problem_text("props-attr-error", e));
        }
        if self.loaded.as_ref().is_some_and(|l| l.blocked) {
            rows.push(field(
                t!("props.downloaded").into_owned(),
                button(
                    "props-unblock",
                    t!("props.unblock"),
                    // Unblock goes once done: the keyboard stays in the window (#795).
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        this.unblock(cx);
                    }),
                ),
                ROW_H,
            ));
        }
        if let Some(e) = self.unblock_error.as_ref() {
            rows.push(problem_text("props-unblock-error", e));
        }
        rows.extend(self.checksum_row(cx));
        card(Icon::Settings, t!("props.attributes").into_owned(), rows)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one card: bar, legend and folder rows"
    )]
    pub(super) fn space_card(&self) -> Option<(AnyElement, f32)> {
        let Some(view) = self.space_view() else {
            return self.space_card_counting();
        };
        let total = view.total.max(1) as f32;
        let mut bar = div()
            .id("props-space-bar")
            .debug_selector(|| "props-space-bar".to_owned())
            .flex()
            .h(px(12.))
            .w_full()
            .rounded(theme::R_FULL)
            .bg(theme::wash_strong())
            .overflow_hidden();
        for (category, bytes) in &view.categories {
            bar = bar.child(
                div()
                    .h_full()
                    .w(relative(*bytes as f32 / total))
                    .bg(category_color(*category)),
            );
        }
        let mut legend = div()
            .flex()
            .flex_wrap()
            .gap_x(theme::s_16())
            .gap_y(theme::s_4());
        for (category, bytes) in &view.categories {
            legend = legend.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .text_size(theme::fs_12())
                    .child(
                        div()
                            .size(theme::scaled_px(8.))
                            .flex_none()
                            .rounded(theme::R_FULL)
                            .bg(category_color(*category)),
                    )
                    .child(
                        div()
                            .text_color(theme::text_muted())
                            .child(category_name(*category)),
                    )
                    .child(div().text_color(theme::text()).child(format_size(*bytes))),
            );
        }
        let lines = view.categories.len().div_ceil(2).max(1) as f32;
        // The bar and its legend are one stop for the keyboard, read as the whole split: a screen
        // reader user can't see the bar, and nothing in it was reachable (#1843).
        let categories = view.categories.clone();
        let mut rows = vec![CardRow {
            element: div()
                .id("props-space-split")
                .a11y_lazy(gpui::Role::ListItem, move || {
                    let parts: Vec<String> = categories
                        .iter()
                        .map(|(category, bytes)| {
                            format!("{} {}", category_name(*category), format_size(*bytes))
                        })
                        .collect();
                    format!("{}: {}", t!("props.space"), parts.join(", "))
                })
                .key_stop()
                .px(theme::s_16())
                .py(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(bar)
                .child(legend)
                .into_any_element(),
            height: 40. + lines * 20.,
        }];
        let biggest = view.largest.first().map_or(1, |(_, b)| (*b).max(1)) as f32;
        for (ix, (name, bytes)) in view.largest.iter().enumerate() {
            // Each folder is a stop of its own, read as "name, size".
            let spoken = format!("{name}, {}", format_size(*bytes));
            rows.push(CardRow {
                element: div()
                    .id(("props-space-folder", ix))
                    .a11y(gpui::Role::ListItem, spoken)
                    .key_stop()
                    .px(theme::s_16())
                    .py(theme::s_8())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .text_size(theme::fs_13())
                            .child(
                                svg()
                                    .path(Icon::Folder.path())
                                    .size(theme::icon())
                                    .flex_none()
                                    .text_color(theme::text_muted()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme::text())
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::text_muted())
                                    .child(format_size(*bytes)),
                            ),
                    )
                    .child(
                        div()
                            .h(px(3.))
                            .w_full()
                            .rounded(theme::R_FULL)
                            .bg(theme::wash())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(*bytes as f32 / biggest))
                                    .rounded(theme::R_FULL)
                                    .bg(theme::signal()),
                            ),
                    )
                    .into_any_element(),
                height: 44.,
            });
        }
        Some(card(Icon::Sort, t!("props.space").into_owned(), rows))
    }

    /// The space card while nothing is counted yet (a drive's file table answers all at once):
    /// there from the start, an empty bar and the rows the folders will fill, so the window
    /// doesn't change its layout when the numbers come.
    fn space_card_counting(&self) -> Option<(AnyElement, f32)> {
        if !self.any_folder() || !matches!(self.counting, Counting::Running) {
            return None;
        }
        let placeholder = |height: f32, width: f32| {
            div()
                .h(px(height))
                .w(relative(width))
                .rounded(theme::R_FULL)
                .bg(theme::wash())
        };
        let mut rows = vec![CardRow {
            element: div()
                .debug_selector(|| "props-space-counting".to_owned())
                .px(theme::s_16())
                .py(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(
                    div()
                        .h(px(12.))
                        .w_full()
                        .rounded(theme::R_FULL)
                        .bg(theme::wash_strong()),
                )
                .child(
                    div()
                        .h(px(16.))
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(t!("props.calculating").into_owned()),
                )
                // The legend's usual lines (`space_card`: 20 px each).
                .child(placeholder(8., 0.7))
                .child(placeholder(8., 0.5))
                .into_any_element(),
            height: 40. + 3. * 20.,
        }];
        // The three biggest folders go here.
        for width in [0.6, 0.45, 0.3] {
            rows.push(CardRow {
                element: div()
                    .px(theme::s_16())
                    .py(theme::s_8())
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(theme::s_8())
                    .h(px(44.))
                    .child(placeholder(8., width))
                    .child(placeholder(3., 1.))
                    .into_any_element(),
                height: 44.,
            });
        }
        Some(card(Icon::Sort, t!("props.space").into_owned(), rows))
    }
}
