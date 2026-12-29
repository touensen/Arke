// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drawing the window: the title bar, the item at the top with its quick actions, the cards
//! in one or two columns, and the footer.

use arke_core::filetype::FileKind;
use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, Focusable, IntoElement, ObjectFit, Render,
    Window, WindowControlArea, div, img, prelude::*, px, svg,
};

use super::cards::button;
use super::window::window_title;
use super::{
    CONTEXT, EST_ACTIONS, EST_FOOTER, EST_GAP, EST_LINE, EST_NAME, EST_TITLE, HERO_H, NextControl,
    PrevControl, Properties, Row, is_drive_root, sc,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::chrome::ChromeExt as _;
use crate::explorer::{caption_buttons, entry_icon, kind_icon};
use crate::theme::{self, UiFont as _};

/// From this width on the cards sit in two columns, below it in one.
const TWO_COLUMNS_FROM: f32 = 680.;
/// Picture or icon of the item at the top.
const HERO: gpui::Pixels = px(96.);

impl Focusable for Properties {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// How much shorter the sides' difference must get before a card leaves its usual side, so a
/// near tie doesn't move the cards around from one item to the next.
const MIN_GAIN: f32 = 40.;

/// In two columns the General card stands on the left and the Times card on the right; this says
/// where the attributes and the space card go, as `(attributes on the left, space on the left)`.
/// The usual place (the space card on the right, the attributes on the left with it, else on the
/// right under the times) stays unless another gets the sides' heights at least [`MIN_GAIN`]
/// closer, so the shorter side doesn't leave a blank below it. A card that isn't there doesn't
/// count.
fn balanced_sides(
    general: f32,
    time: f32,
    security: Option<f32>,
    space: Option<f32>,
) -> (bool, bool) {
    let apart = |(security_left, space_left): (bool, bool)| {
        let (mut left, mut right) = (general, time);
        for (height, on_left) in [(security, security_left), (space, space_left)] {
            let height = height.unwrap_or(0.);
            if on_left {
                left += height;
            } else {
                right += height;
            }
        }
        (left - right).abs()
    };
    let mut best = (space.is_some(), false);
    for candidate in [(true, false), (false, false), (true, true), (false, true)] {
        if apart(candidate) + MIN_GAIN <= apart(best) {
            best = candidate;
        }
    }
    best
}

fn action(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .icon(icon)
        .in_row()
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

impl Properties {
    /// The picture or icon, the name, what is worth knowing about the item and the quick actions.
    #[expect(
        clippy::too_many_lines,
        reason = "one layout: picture, name and summary"
    )]
    fn hero(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        let loaded = self.loaded.as_ref();
        let single = self.single();
        let drive = self.is_drive();
        let picture = loaded.is_some_and(|l| l.picture);
        let inner: AnyElement = match (loaded.and_then(|l| l.icon.clone()), single) {
            (Some(image), _) if picture => img(image)
                .debug_selector(|| "props-picture".to_owned())
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            (Some(image), _) => img(image)
                .debug_selector(|| "props-icon".to_owned())
                .size(px(56.))
                .into_any_element(),
            (None, Some(_)) if drive => svg()
                .path(Icon::Drive.path())
                .size(px(56.))
                .text_color(theme::text_muted())
                .into_any_element(),
            (None, Some(row)) => entry_icon(&row.entry, px(60.)),
            (None, None) => kind_icon(
                if !self.rows().is_empty() && self.rows().iter().all(|r| r.entry.is_dir_like()) {
                    FileKind::Folder
                } else {
                    FileKind::Other
                },
                px(60.),
            ),
        };
        let thumb = div()
            .id("props-hero")
            .debug_selector(|| "props-hero".to_owned())
            .size(HERO)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .rounded(theme::r_12())
            .bg(theme::card())
            .border_1()
            .border_color(theme::line())
            .when(picture, |d| d.shadow(theme::elev_1()))
            .child(inner);
        let editable = single.is_some_and(|r| !is_drive_root(&r.path)) && !self.is_archived();
        let title: AnyElement = if editable {
            div()
                .id("props-name")
                .debug_selector(|| "props-name".to_owned())
                .w_full()
                .min_w_0()
                .h(theme::h_ctl())
                .px(theme::s_8())
                .flex()
                .items_center()
                .rounded(theme::r_8())
                .bg(theme::surface())
                .border_1()
                .border_color(if self.name_error.is_some() {
                    theme::danger()
                } else {
                    theme::line_strong()
                })
                .text_size(theme::fs_15())
                // The field is named "Name" for screen readers (`text_input.rs`).
                .when(crate::a11y::active(), |d| {
                    d.child(crate::a11y::label_scope(t!("col.name").into_owned().into()))
                })
                .child(self.name_input.clone())
                .when(crate::a11y::active(), |d| {
                    d.child(crate::a11y::end_label_scope())
                })
                .into_any_element()
        } else {
            let text = match (single, loaded.and_then(|l| l.drive.as_ref())) {
                (_, Some(d)) if !d.label.is_empty() => format!("{} ({})", d.label, self.name),
                (Some(_), _) => self.name.clone(),
                _ => tn!("props.items", self.targets.len()).into_owned(),
            };
            // Read out as the window's heading: the name has no field to be read from here.
            div()
                .id("props-title")
                .a11y(gpui::Role::Heading, text.clone())
                .w_full()
                .min_w_0()
                .text_size(theme::fs_20())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
                .truncate()
                .child(text)
                .into_any_element()
        };
        let lines = self.summary();
        let actions = self.actions(cx);
        let height = (EST_NAME
            + lines.len() as f32 * EST_LINE
            + actions.as_ref().map_or(0., |(_, h)| h + 8.))
        .max(HERO_H);
        let element = div()
            .flex()
            .items_start()
            .gap(theme::s_16())
            .child(thumb)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_6())
                    .child(title)
                    .when_some(self.name_error.as_ref(), |d, e| {
                        d.child(
                            div()
                                .id("props-name-error")
                                .debug_selector(|| "props-name-error".to_owned())
                                .a11y_live(gpui::Role::Alert, e.clone())
                                .text_size(theme::fs_12())
                                .text_color(theme::danger())
                                .child(e.clone()),
                        )
                    })
                    .children(lines.into_iter().enumerate().map(|(ix, line)| {
                        let spoken = line.clone();
                        div()
                            .id(("props-summary", ix))
                            .a11y_text(move || spoken)
                            .text_size(theme::fs_13())
                            .text_color(theme::text_muted())
                            .child(line)
                    }))
                    .children(actions.map(|(a, _)| div().pt(theme::s_4()).child(a))),
            )
            .into_any_element();
        (element, height)
    }

    /// Open, Copy path, ... for what is shown.
    fn actions(&self, cx: &mut Context<Self>) -> Option<(AnyElement, f32)> {
        self.loaded.as_ref()?;
        let single = self.single();
        let mut row = div().flex().flex_wrap().gap(theme::s_8());
        // A file in an archive is opened from the list, which unpacks it first.
        let packed = |item: &&Row| !item.entry.is_dir_like() && self.is_archived();
        if let Some(item) = single.filter(|item| !packed(item)) {
            row = row.child(action(
                "props-act-open",
                Icon::Open,
                t!("props.act_open"),
                cx.listener(|this, _: &ClickEvent, _, cx| this.open_item(cx)),
            ));
            if item.entry.is_dir_like() && !self.is_drive() {
                row = row.child(action(
                    "props-act-tab",
                    Icon::TabOpen,
                    t!("menu.open_in_new_tab"),
                    cx.listener(|this, _: &ClickEvent, _, cx| this.open_in_new_tab(cx)),
                ));
            } else if !item.entry.is_dir_like() {
                row = row.child(action(
                    "props-act-with",
                    Icon::OpenWith,
                    t!("props.act_open_with"),
                    cx.listener(|this, _: &ClickEvent, window, _| this.change_app(window)),
                ));
            }
        }
        row = row.child(action(
            "props-act-copy",
            Icon::CopyPath,
            t!("menu.copy_path"),
            cx.listener(|this, _: &ClickEvent, _, _| this.copy_path()),
        ));
        if let Some(item) = single {
            if item.entry.is_dir_like() && !self.is_drive() {
                let pinned = self.is_favorite(cx);
                row = row.child(action(
                    "props-act-fav",
                    Icon::Pin,
                    if pinned {
                        t!("props.act_unfavorite")
                    } else {
                        t!("props.act_favorite")
                    },
                    cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_favorite(cx)),
                ));
            } else if !item.entry.is_dir_like() {
                let path = item.path.clone();
                row = row.child(action(
                    "props-act-show",
                    Icon::External,
                    t!("props.act_show"),
                    cx.listener(move |_, _: &ClickEvent, _, cx| Self::reveal(&path, cx)),
                ));
            }
        }
        let error = self.action_error.as_ref().map(|e| {
            div()
                .id("props-action-error")
                .debug_selector(|| "props-action-error".to_owned())
                .a11y_live(gpui::Role::Alert, e.clone())
                .text_size(theme::fs_12())
                .text_color(theme::danger())
                .child(e.clone())
        });
        let height = EST_ACTIONS + if error.is_some() { 20. } else { 0. };
        Some((
            div()
                .flex()
                .flex_col()
                .gap(theme::s_6())
                .child(row)
                .children(error)
                .into_any_element(),
            height,
        ))
    }

    fn title_bar(&self, window: &Window) -> AnyElement {
        let title = window_title(&self.targets);
        div()
            .flex_none()
            .h(px(EST_TITLE))
            .flex()
            .items_center()
            .child(
                div()
                    .id("props-titlebar")
                    .caption_area(WindowControlArea::Drag)
                    .flex_1()
                    // Or a long name keeps its width and pushes the buttons out (#2993).
                    .min_w_0()
                    .h_full()
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Info.path())
                            .size(theme::icon())
                            .flex_none()
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_13())
                            .text_color(theme::text_muted())
                            .child(title),
                    ),
            )
            .child(div().pr(theme::s_8()).child(caption_buttons(window)))
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .flex_col()
            .gap(theme::s_6())
            .when_some(self.native_error.as_ref(), |d, e| {
                d.child(
                    div()
                        .id("props-native-error")
                        .debug_selector(|| "props-native-error".to_owned())
                        .a11y_live(gpui::Role::Alert, e.clone())
                        .text_size(theme::fs_12())
                        .text_color(theme::danger())
                        .child(e.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    // Windows' own Properties dialog; other systems have no dialog of their own
                    // to hand over to (the desktop's file manager may be Arke), so the space stays
                    // and Close keeps its corner. Nor has Windows one for what is in an archive.
                    .child(if cfg!(windows) && !self.is_archived() {
                        button(
                            "props-native",
                            t!("props.windows_properties"),
                            cx.listener(|this, _: &ClickEvent, window, _| {
                                this.windows_properties(window);
                            }),
                        )
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(button(
                        "props-close",
                        t!("props.close"),
                        cx.listener(|this, _: &ClickEvent, window, _| this.close_window(window)),
                    )),
            )
            .into_any_element()
    }
}

impl Render for Properties {
    #[expect(
        clippy::too_many_lines,
        reason = "one layout: hero, the two columns of cards, footer"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The window's own frame: whether it builds names for a screen reader is its own state,
        // not that of the window drawn before it.
        crate::a11y::sync(window);
        crate::redraw::drawing(cx.entity_id());
        self.sync_rename_keys(window, cx);
        // Screen readers (and the taskbar) name the window by its title: it follows a rename, as
        // the title bar drawn below does.
        let title = window_title(&self.targets);
        if title != self.shown_title {
            window.set_window_title(&title);
            self.shown_title = title;
        }
        let columns = f32::from(window.bounds().size.width) >= sc(TWO_COLUMNS_FROM);
        self.columns.set(if columns { 2 } else { 1 });
        let mut estimate = EST_TITLE + EST_FOOTER + 8. + 32.;
        let body = if self.loaded.is_some() {
            let (hero, hero_h) = self.hero(cx);
            estimate += hero_h + EST_GAP;
            let general = self.general_card(cx);
            let time = self.time_card();
            // A drive has no attributes to set here, nor has anything in an archive.
            let settable = !self.is_drive() && !self.is_archived();
            let security = settable.then(|| self.security_card(cx));
            let space = self.space_card();
            // Where the attributes and the space card go: in two columns, wherever the sides end
            // up closest in height, so the shorter one doesn't leave a blank below it.
            let (security_left, space_left) = if columns {
                balanced_sides(
                    general.1,
                    time.as_ref().map_or(0., |t| t.1),
                    security.as_ref().map(|s| s.1),
                    space.as_ref().map(|s| s.1),
                )
            } else {
                (true, false)
            };
            let mut left: Vec<(AnyElement, f32)> = vec![general];
            let mut right: Vec<(AnyElement, f32)> = Vec::new();
            right.extend(time);
            for (card, to_left) in [(space, space_left), (security, security_left)] {
                if to_left {
                    left.extend(card);
                } else {
                    right.extend(card);
                }
            }
            let stack = |cards: Vec<(AnyElement, f32)>| {
                let height = cards.iter().map(|(_, h)| h).sum::<f32>();
                let element = div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_12())
                    .children(cards.into_iter().map(|(c, _)| c));
                (element, height)
            };
            let (left, left_h) = stack(left);
            let (right, right_h) = stack(right);
            let grid = if columns {
                estimate += left_h.max(right_h);
                div()
                    .flex()
                    .items_start()
                    .gap(theme::s_16())
                    .child(
                        left.id("props-col-left")
                            .debug_selector(|| "props-col-left".to_owned())
                            .flex_1()
                            .min_w_0(),
                    )
                    .when(right_h > 0., |d| {
                        d.child(
                            right
                                .id("props-col-right")
                                .debug_selector(|| "props-col-right".to_owned())
                                .flex_1()
                                .min_w_0(),
                        )
                    })
            } else {
                estimate += left_h + right_h + if right_h > 0. { EST_GAP } else { 0. };
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_12())
                    .child(
                        left.id("props-col-left")
                            .debug_selector(|| "props-col-left".to_owned()),
                    )
                    .when(right_h > 0., |d| d.child(right))
            };
            div()
                .flex()
                .flex_col()
                .gap(theme::s_12())
                .child(hero)
                .child(grid)
                .into_any_element()
        } else {
            estimate += 120.;
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text_muted())
                .child(t!("props.calculating").to_string())
                .into_any_element()
        };
        // Worked out in sizes at 100%.
        self.estimate.set(sc(estimate));
        self.fit_window(window, cx);
        div()
            .id("properties")
            // The window's keys are here from the start: a screen reader is told it is in the
            // Properties of the item, not just in a window with nothing focused (#795).
            .a11y_lazy(gpui::Role::Dialog, || window_title(&self.targets))
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::close))
            // Tab and Shift+Tab go round the window's controls: the name, the actions, the
            // links, the check boxes and the buttons (#795). Not `keynav::next`: its scrolling
            // into view follows the page that set it last, which may be in another window, and
            // this window is sized to show its content.
            .on_action(|_: &NextControl, window, cx| window.focus_next(cx))
            .on_action(|_: &PrevControl, window, cx| window.focus_prev(cx))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame())
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            .child(self.title_bar(window))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .mx(theme::s_8())
                    .rounded(theme::r_12())
                    .bg(theme::paper())
                    .overflow_hidden()
                    .child(
                        div()
                            .id("props-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .p(theme::s_16())
                            .child(body),
                    ),
            )
            .child(self.footer(cx))
            .children(self.rename_question(window, cx))
            // Over everything: the edges that resize the window where the system doesn't.
            .children(crate::chrome::resize_frame(window))
    }
}

#[cfg(test)]
mod tests {
    use super::balanced_sides;

    #[test]
    fn the_usual_sides_stay_when_they_are_level_enough() {
        // A file: no space card, the attributes under the times.
        assert_eq!(balanced_sides(250., 180., Some(180.), None), (false, false));
        // A folder: the space card on the right, the attributes under General.
        assert_eq!(
            balanced_sides(250., 180., Some(180.), Some(300.)),
            (true, false)
        );
    }

    #[test]
    fn a_much_taller_side_gives_a_card_to_the_other() {
        // Tall attributes under General leave the right side short: the attributes go under the
        // times and the space card to the left, which brings the sides within 40 of each other.
        assert_eq!(
            balanced_sides(200., 180., Some(400.), Some(100.)),
            (false, true)
        );
        // A space card too tall for either side to match stays where it is.
        assert_eq!(
            balanced_sides(250., 180., Some(180.), Some(900.)),
            (true, false)
        );
        // No cards to place: nothing moves.
        assert_eq!(balanced_sides(200., 180., None, None), (false, false));
    }
}
