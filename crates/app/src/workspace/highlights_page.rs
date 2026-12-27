// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The highlights of a feature release, in What's new's tab: shown once after an update to a
//! version whose highlights have steps (`arke_notes::Step`), and again from their pictures on the
//! list (`whats_new_page.rs`, which owns the tab and opens and closes this). Each highlight is a
//! page: its name and what it is for, its steps on the left, and on the right the picture or the
//! clip of the step chosen, over soft lights of its own (`full_page.rs` has what it shares with the
//! welcome page). The row at the bottom goes from one to the next, or to the list of everything
//! else that changed.
//! The arrow keys go through the steps of all the highlights in turn, Tab through the controls.
//! Escape goes back to the list it was opened from, or closes the tab after an update.

use gpui::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, MouseButton, MouseDownEvent,
    NavigationDirection, Stateful, Subscription, Window, div, point, prelude::*, px,
};
use rust_i18n::t;

use super::Workspace;
use super::full_page::{self, Layout, Lights, Player};
use crate::a11y::A11yExt as _;
use crate::components::{Button, ButtonSize, ButtonVariant};
use crate::keynav::KeyStop as _;
use crate::theme::{self, OverLights};
use crate::whats_new::{self, Highlight, Media};

/// One highlight as the page shows it.
struct Item {
    title: String,
    lead: String,
    steps: Vec<ItemStep>,
    /// Its picture's name, which says what "Try it" does.
    media: String,
}

struct ItemStep {
    title: String,
    text: String,
    media: Media,
}

impl Item {
    /// `None` for a highlight without steps, or whose pictures this build doesn't have.
    fn of(highlight: &Highlight) -> Option<Self> {
        let media = highlight.media.clone()?;
        let names = arke_notes::pictures(&media, highlight.steps.len());
        let steps: Vec<ItemStep> = highlight
            .steps
            .iter()
            .zip(&names)
            .map(|(step, name)| {
                Some(ItemStep {
                    title: whats_new::plain(&step.title),
                    text: whats_new::plain(&step.text),
                    media: whats_new::media(name)?,
                })
            })
            .collect::<Option<_>>()?;
        (!steps.is_empty()).then(|| Self {
            title: whats_new::plain(&highlight.title),
            lead: whats_new::card_text(&highlight.text),
            steps,
            media,
        })
    }
}

/// Whether `highlight` can be shown here: it has steps, and this build their pictures.
pub(super) fn has_page(highlight: &Highlight) -> bool {
    Item::of(highlight).is_some()
}

/// What a "Try it" button does. The page stays in its tab, to come back to.
type TryIt = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

/// What to try right away for the highlight whose picture is `media`.
fn try_it(media: &str) -> Option<TryIt> {
    Some(match media {
        "tags" => Workspace::try_tags,
        "workspaces" => |ws, window, cx| ws.toggle_new_workspace(window, cx),
        "favorites" => |ws, window, cx| ws.show_shelf(&super::ShowShelf, window, cx),
        "own-menu" => Workspace::open_settings_for_menu,
        _ => return None,
    })
}

pub(crate) struct HighlightsPage {
    /// The version's number, "0.15".
    version: String,
    items: Vec<Item>,
    /// The highlight and its step shown.
    at: (usize, usize),
    /// Opened from the list, which is what is shown again after it.
    from_list: bool,
    /// The step's picture.
    player: Entity<Player>,
    /// The theme the picture is for.
    dark: bool,
    lights: Lights,
    focus: FocusHandle,
    /// The steps', by their place.
    step_focus: Vec<FocusHandle>,
    layout: Layout,
    _release: Subscription,
}

pub(crate) enum HighlightsEvent {
    /// Seen, or not wanted: back to the list this was opened from, or the tab closes.
    Close,
    /// On to the list of everything that changed.
    Rest,
    /// Try the highlight shown.
    Try(TryIt),
}

impl EventEmitter<HighlightsEvent> for HighlightsPage {}

impl HighlightsPage {
    /// `items` can't be empty.
    fn new(
        version: String,
        items: Vec<Item>,
        at: usize,
        from_list: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let at = at.min(items.len() - 1);
        let dark = theme::is_dark();
        let picture = items[at].steps[0].media.of(dark);
        let player = cx.new(|cx| Player::new("highlights-stage", picture, window, cx));
        let most = items.iter().map(|item| item.steps.len()).max().unwrap_or(1);
        let step_focus: Vec<FocusHandle> = (0..most).map(|_| cx.focus_handle()).collect();
        Self {
            version,
            items,
            at: (at, 0),
            from_list,
            player,
            dark,
            lights: Lights::new("highlights-lights", at),
            focus: cx.focus_handle(),
            step_focus,
            layout: Layout::new(),
            _release: cx.on_release(|this, cx| this.lights.forget(cx)),
        }
    }

    /// Another tab is shown: nothing plays until this one is again.
    pub(super) fn rest(&self, cx: &mut App) {
        self.player.update(cx, |player, cx| player.rest(cx));
    }

    /// Whether the keyboard is on the page.
    fn has_keys(&self, window: &Window, cx: &App) -> bool {
        // A control that isn't drawn yet isn't known to be inside the page.
        self.focus.contains_focused(window, cx)
            || self.step_focus.iter().any(|step| step.is_focused(window))
    }

    /// Where the keyboard goes when the page is shown: the step chosen.
    pub(super) fn step_handle(&self) -> &FocusHandle {
        &self.step_focus[self.at.1]
    }

    /// Shows step `at`; the picture shown stays until the new one is there.
    fn show(&mut self, at: (usize, usize), cx: &mut Context<Self>) {
        if at == self.at {
            return;
        }
        if at.0 != self.at.0 {
            self.lights.go(at.0);
            self.layout.scroll.set_offset(point(px(0.), px(0.)));
        }
        self.at = at;
        self.change_picture(cx);
        cx.notify();
    }

    fn change_picture(&self, cx: &mut Context<Self>) {
        let picture = self.items[self.at.0].steps[self.at.1].media.of(self.dark);
        self.player
            .update(cx, |player, cx| player.show(picture, cx));
    }

    /// The step after the one shown, or before it, on into the next highlight; `None` at the ends.
    fn beside(&self, forward: bool) -> Option<(usize, usize)> {
        let (item, step) = self.at;
        if forward {
            if step + 1 < self.items[item].steps.len() {
                Some((item, step + 1))
            } else {
                (item + 1 < self.items.len()).then_some((item + 1, 0))
            }
        } else if step > 0 {
            Some((item, step - 1))
        } else {
            let item = item.checked_sub(1)?;
            Some((item, self.items[item].steps.len() - 1))
        }
    }

    /// Another highlight, from its first step.
    fn turn_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let item = if forward {
            Some(self.at.0 + 1).filter(|item| *item < self.items.len())
        } else {
            self.at.0.checked_sub(1)
        };
        if let Some(item) = item {
            self.show((item, 0), cx);
        }
    }

    fn on_key(&mut self, e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        let forward = match e.keystroke.key.as_str() {
            "escape" => {
                cx.emit(HighlightsEvent::Close);
                cx.stop_propagation();
                return;
            }
            "tab" => {
                if m.shift {
                    crate::keynav::prev(window, cx);
                } else {
                    crate::keynav::next(window, cx);
                }
                cx.stop_propagation();
                return;
            }
            "down" | "right" => true,
            "up" | "left" => false,
            _ => return,
        };
        if let Some(at) = self.beside(forward) {
            self.show(at, cx);
        }
        let step = self.step_handle().clone();
        crate::keynav::focus(&step, window, cx);
        cx.stop_propagation();
    }

    /// Step `n` of the highlight shown: its number, its name, and what it says once chosen.
    fn step(&self, n: usize, ink: &OverLights, cx: &mut Context<Self>) -> Stateful<Div> {
        let steps = &self.items[self.at.0].steps;
        let (step, many) = (&steps[n], steps.len());
        let on = n == self.at.1;
        let at = (self.at.0, n);
        let spoken = step.title.clone();
        let described = step.text.clone();
        // One of its own on every page: a screen reader would hear the step it is on renamed
        // before it hears the one the page opens at.
        let id = gpui::SharedString::from(format!("highlights-step-{}-{n}", at.0));
        full_page::choice(id, on, ink)
            .debug_selector(move || format!("highlights-step-{n}"))
            .a11y(gpui::Role::Tab, spoken)
            .aria_selected(on)
            .a11y_node(move |node| {
                node.set_description(described);
                node.set_position_in_set(n + 1);
                node.set_size_of_set(many);
            })
            .track_focus(&self.step_focus[n].clone().tab_stop(on))
            .key_stop()
            .child(
                div()
                    .flex_none()
                    // Grows with the text, so it stays level with the title beside it.
                    .size(theme::width_for_text(24.))
                    .rounded(theme::R_FULL)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme::fs_12())
                    .font_weight(theme::FW_STRONG)
                    .map(|d| {
                        if on {
                            d.bg(theme::signal()).text_color(theme::on_signal())
                        } else {
                            d.bg(ink.line).text_color(ink.soft)
                        }
                    })
                    .child((n + 1).to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .text_color(if on { ink.text } else { ink.soft })
                            .child(step.title.clone()),
                    )
                    .when(on, |d| {
                        d.child(
                            div()
                                .text_size(theme::fs_13())
                                .text_color(ink.soft)
                                .child(step.text.clone()),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show(at, cx);
                let step = this.step_handle().clone();
                window.focus(&step, cx);
            }))
    }

    /// The highlight's name, what it is for, its steps and its "Try it" button.
    fn words(&self, ink: &OverLights, cx: &mut Context<Self>) -> Div {
        let item = &self.items[self.at.0];
        let steps: Vec<_> = (0..item.steps.len())
            .map(|n| self.step(n, ink, cx))
            .collect();
        let try_it = try_it(&item.media).map(|act| {
            div().flex().pt(theme::s_12()).child(
                full_page::outlined("highlights-try", t!("whats_new.try").into_owned(), ink)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(HighlightsEvent::Try(act)))),
            )
        });
        div()
            .flex()
            .flex_col()
            .child(full_page::title(
                "highlights-title",
                item.title.clone(),
                ink,
            ))
            .child(full_page::lead("highlights-lead", item.lead.clone(), ink))
            .child(
                div()
                    .id("highlights-steps")
                    .a11y(gpui::Role::TabList, item.title.clone())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .children(steps),
            )
            .children(try_it)
    }

    /// The row at the bottom: the highlights by name, then the ways on.
    fn foot(&self, ink: &OverLights, cx: &mut Context<Self>) -> Div {
        let last = self.at.0 + 1 == self.items.len();
        let names = self.items.iter().enumerate().map(|(ix, item)| {
            let on = ix == self.at.0;
            full_page::foot_name(("highlights-name", ix), item.title.clone(), on, ink)
                .on_click(cx.listener(move |this, _, _, cx| this.show((ix, 0), cx)))
        });
        // In a narrow page the names have no room; the buttons and the arrow keys go on.
        let names = if self.layout.narrow() {
            div().flex_1().into_any_element()
        } else {
            full_page::foot_names("highlights-names", self.heading(), names).into_any_element()
        };
        // One control to the end: the keyboard stays on it when its name changes.
        let on = if last {
            let label = if self.from_list {
                t!("layout.done")
            } else {
                t!("welcome.start")
            };
            Button::new("highlights-next", label.into_owned())
                .on_click(cx.listener(|_, _, _, cx| cx.emit(HighlightsEvent::Close)))
        } else {
            Button::new("highlights-next", t!("whats_new.next").into_owned())
                .on_click(cx.listener(|this, _, _, cx| this.turn_page(true, cx)))
        };
        self.layout
            .foot(ink)
            .child(names)
            .child(
                full_page::quiet("highlights-rest", t!("whats_new.rest").into_owned(), ink)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HighlightsEvent::Rest))),
            )
            // From the list the button before this one is the way back to it.
            .when(!last && !self.from_list, |d| {
                d.child(
                    full_page::quiet("highlights-skip", t!("conflict.skip").into_owned(), ink)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(HighlightsEvent::Close))),
                )
            })
            .child(
                on.variant(ButtonVariant::Primary)
                    .size(ButtonSize::Regular)
                    .key_stop(),
            )
    }

    /// "New in Arke 0.15".
    pub(super) fn heading(&self) -> String {
        t!("whats_new.in_version", version = self.version).into_owned()
    }
}

impl gpui::Render for HighlightsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if theme::is_dark() != self.dark {
            self.dark = theme::is_dark();
            self.lights.settle();
            self.change_picture(cx);
        }
        let ink = theme::over_lights();
        // A name in the bottom row goes with the row's names.
        if self.layout.begin(window) && self.has_keys(window, cx) {
            let step = self.step_handle().clone();
            window.focus(&step, cx);
        }
        let measure = self.layout.measure(|this: &mut Self| &mut this.layout, cx);
        let stage = self.layout.stage(window);
        self.player.update(cx, |player, _| player.set_size(stage));
        let words = self.words(&ink, cx);
        let picture = self.player.clone().into_any_element();
        let middle = self
            .layout
            .middle("highlights-middle", words, (picture, stage));
        let heading = self.heading();
        let item = &self.items[self.at.0];
        let said = format!("{}. {}", item.title, item.lead);
        let turned = |forward| {
            cx.listener(move |this: &mut Self, _: &gpui::MouseUpEvent, _, cx| {
                this.turn_page(forward, cx);
                cx.stop_propagation();
            })
        };
        let (back, on) = (turned(false), turned(true));
        div()
            .id("highlights")
            .debug_selector(|| "highlights".to_owned())
            .key_context("HighlightsPage")
            .relative()
            .size_full()
            .overflow_hidden()
            .on_key_down(cx.listener(Self::on_key))
            // A click beside the controls leaves the keyboard on the page.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if !this.has_keys(window, cx) {
                        window.focus(&this.focus, cx);
                    }
                }),
            )
            .on_mouse_up(MouseButton::Navigate(NavigationDirection::Back), back)
            .on_mouse_up(MouseButton::Navigate(NavigationDirection::Forward), on)
            .child(measure)
            .child(self.lights.draw(self.dark))
            .child(crate::motion::appear(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .text_size(theme::fs_14())
                    .child(
                        div()
                            .id("highlights-page")
                            .track_focus(&self.focus)
                            .a11y(gpui::Role::Group, heading)
                            .a11y_announce(move || Some(said))
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(middle)
                            .child(self.foot(&ink, cx)),
                    ),
                "highlights-appear",
                0.,
                0.,
            ))
    }
}

/// The pages of `highlights` that have one, starting on highlight `at` of them; `None` when none
/// has. `from_list`: opened from What's new's list, not by an update.
pub(super) fn open(
    version: &str,
    highlights: &[Highlight],
    at: usize,
    from_list: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<HighlightsPage>> {
    let items: Vec<Item> = highlights.iter().filter_map(Item::of).collect();
    if items.is_empty() {
        return None;
    }
    let at = highlights.iter().take(at).filter(|h| has_page(h)).count();
    let version = whats_new::short_version(version);
    Some(cx.new(|cx| HighlightsPage::new(version, items, at, from_list, window, cx)))
}

impl Workspace {
    /// The tags' list, over the folder of the tab What's new was opened from, or over the user's
    /// own folder in a new tab when that one shows a page.
    fn try_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(folder) = self.folder_before_whats_new() {
            self.activate(folder, window, cx);
        } else if self.active_shows_page() {
            self.open_child_tab(self.active, super::home(), true, window, cx);
        }
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.hold_tag_list(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_try_it_names_a_picture() {
        for media in ["tags", "workspaces", "favorites", "own-menu"] {
            assert!(try_it(media).is_some(), "{media}");
        }
        assert!(try_it("cards").is_none());
    }
}
