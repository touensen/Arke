// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The small card that makes a workspace of the open tabs, or changes the name and the icon of
//! one there is. It comes up over the sidebar's bottom row: the icon, the name, and a line saying
//! what is saved. A click on the icon unfolds the colors, the letter, the dot and the glyphs, and
//! a row that chooses a file. Nothing is changed until Enter or its button: the window does it
//! then ([`Workspace::card_done`]).

use std::rc::Rc;

use arke_core::tags::TagColor;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    KeyBinding, KeyDownEvent, MouseDownEvent, Pixels, SharedString, Subscription, Window, actions,
    div, point, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonSize, ButtonVariant};
use crate::explorer::tagging::{OnPick, Pick, color_row};
use crate::keynav::KeyStop as _;
use crate::motion;
use crate::redraw::Stores;
use crate::saved_workspaces::{WorkspaceStore, clean_name, same_name};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};
use crate::workspace_icon::{self, GLYPHS, WorkspaceIcon};

actions!(workspace_card, [CardNext, CardPrev, CardClose]);

const CONTEXT: &str = "WorkspaceCard";

/// How many icons are side by side.
const COLUMNS: usize = 7;

pub(crate) fn bind_keys(cx: &mut App) {
    let ctx = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("tab", CardNext, ctx),
        KeyBinding::new("shift-tab", CardPrev, ctx),
        KeyBinding::new("escape", CardClose, ctx),
    ]);
}

/// What the card is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum For {
    /// The open tabs, as a new workspace.
    New,
    /// The name of this workspace.
    Rename(String),
    /// The icon of this workspace: its choices are unfolded.
    Icon(String),
}

impl For {
    /// The workspace changed; `None` for a new one.
    fn of(&self) -> Option<&str> {
        match self {
            Self::New => None,
            Self::Rename(name) | Self::Icon(name) => Some(name),
        }
    }
}

/// What the card is at, and on which side of it: a control or a row of them as last drawn.
#[derive(Clone, Copy, Debug)]
pub(super) enum CardAt {
    Above(Bounds<Pixels>),
    Beside(Bounds<Pixels>),
    Below(Bounds<Pixels>),
}

/// An icon and its color.
pub(super) type Look = (Option<WorkspaceIcon>, TagColor);

/// What the card asks the window to do.
#[derive(Clone, Debug)]
pub(super) enum CardEvent {
    /// Make the workspace, or change it, under this name and look; the card closes.
    Done { name: String, look: Look },
    /// An icon from a file chosen in Windows' dialog, which goes on the card.
    File,
    /// It closes without "Done"; `keep`: the look its workspace has from now on all the same.
    Closed { keep: Option<Look> },
}

/// Why the name typed can't be the workspace's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unfit {
    Empty,
    Taken,
}

pub(super) struct WorkspaceCard {
    what: For,
    at: CardAt,
    /// How far up from the window's bottom the top of what it is at was: it stays there as the
    /// window changes its height.
    from_bottom: Pixels,
    /// The control that opened it, whose click closes it again.
    opener: Option<Bounds<Pixels>>,
    name: Entity<TextInput>,
    look: Look,
    /// How many tabs a new workspace would have.
    tabs: usize,
    /// The choices of icon are shown, and the strip of hues with them.
    unfolded: bool,
    hues: bool,
    scope: FocusHandle,
    /// The icons and the colors: one Tab stop each.
    icons: FocusHandle,
    colors: FocusHandle,
    /// Closed without a choice, and fading out until the window drops it.
    leaving: bool,
    /// What the keyboard goes to as it is next drawn.
    focus_next: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CardEvent> for WorkspaceCard {}

impl Focusable for WorkspaceCard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.scope.clone()
    }
}

/// What a card opens with.
pub(super) struct Opening {
    pub(super) at: CardAt,
    pub(super) opener: Option<Bounds<Pixels>>,
    pub(super) name: String,
    pub(super) look: Look,
    pub(super) tabs: usize,
}

impl WorkspaceCard {
    pub(super) fn new(
        what: For,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Opening {
            at,
            opener,
            name,
            look,
            tabs,
        } = opening;
        let input =
            cx.new(|cx| TextInput::new(t!("workspaces.name_hint").into_owned(), cx).key_stop());
        input.update(cx, |input, cx| {
            input.set_text(name, cx);
            input.select_all_text(cx);
        });
        let scope = cx.focus_handle();
        let icons = cx.focus_handle().tab_index(0).tab_stop(true);
        let unfolded = matches!(what, For::Icon(_));
        let first = if unfolded {
            icons.clone()
        } else {
            input.read(cx).focus_handle(cx)
        };
        window.focus(&first, cx);
        let mut subscriptions = crate::redraw::follow(Stores::WORKSPACES, cx);
        subscriptions.push(cx.subscribe(&input, |this, _, event, cx| match event {
            InputEvent::Confirm => this.done(cx),
            InputEvent::Cancel => this.close(cx),
            InputEvent::Changed => cx.notify(),
        }));
        // The keyboard went elsewhere in the window (Ctrl+T, another tab): the card doesn't stay
        // over it. Windows' own dialog for a file only takes the window's turn.
        subscriptions.push(cx.on_focus_out(&scope, window, |this, _, window, cx| {
            if window.is_window_active() {
                this.left(cx);
            }
        }));
        let (CardAt::Above(rect) | CardAt::Beside(rect) | CardAt::Below(rect)) = at;
        Self {
            what,
            at,
            from_bottom: window.viewport_size().height - rect.top(),
            opener,
            name: input,
            hues: matches!(look.1, TagColor::Custom(_)),
            look,
            tabs,
            unfolded,
            scope,
            icons,
            colors: cx.focus_handle().tab_index(0).tab_stop(true),
            leaving: false,
            focus_next: None,
            _subscriptions: subscriptions,
        }
    }

    /// Whether it is for a new workspace.
    pub(super) fn is_new(&self) -> bool {
        self.what == For::New
    }

    /// The keyboard is on it.
    pub(super) fn has_keys(&self, window: &Window, cx: &App) -> bool {
        self.scope.contains_focused(window, cx)
    }

    /// Esc, "Cancel" and "+" again: nothing on it is kept.
    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.close_keeping(None, cx);
    }

    /// The user went on elsewhere in the window: an icon or a color picked for a workspace there
    /// is stays picked (#2740), with Undo on the notice. A new workspace isn't made that way.
    fn left(&mut self, cx: &mut Context<Self>) {
        let keep = (!self.is_new()).then(|| self.look.clone());
        self.close_keeping(keep, cx);
    }

    fn close_keeping(&mut self, keep: Option<Look>, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.leaving, true) {
            cx.emit(CardEvent::Closed { keep });
        }
    }

    /// The picture a file gave. The keyboard goes back to the name, where Enter is done: on the
    /// row that opened Windows' dialog it would open that again.
    pub(super) fn set_icon(&mut self, icon: WorkspaceIcon, cx: &mut Context<Self>) {
        self.look.0 = Some(icon);
        self.focus_next = Some(self.name.read(cx).focus_handle(cx));
        cx.notify();
    }

    /// The name as it would be saved, or why it can't be.
    fn fit_name(&self, cx: &App) -> Result<String, Unfit> {
        let name = clean_name(&self.name.read(cx).committed_text());
        if name.is_empty() {
            return Err(Unfit::Empty);
        }
        let own = self.what.of().is_some_and(|own| same_name(own, &name));
        let taken = !own
            && WorkspaceStore::try_global(cx)
                .is_some_and(|store| store.read(cx).workspaces().get(&name).is_some());
        if taken { Err(Unfit::Taken) } else { Ok(name) }
    }

    /// Enter and the filled button.
    fn done(&mut self, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        if let Ok(name) = self.fit_name(cx) {
            self.leaving = true;
            let look = self.look.clone();
            cx.emit(CardEvent::Done { name, look });
        }
    }

    /// Unfolds the choices of icon, or folds them away.
    fn unfold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unfolded = !self.unfolded;
        // Not on what is no longer there.
        if !self.unfolded && (self.icons.is_focused(window) || self.colors.is_focused(window)) {
            let name = self.name.read(cx).focus_handle(cx);
            window.focus(&name, cx);
        }
        cx.notify();
    }

    // --- The icons ---

    /// How many choices there are: the letter, the dot and the glyphs.
    const CHOICES: usize = GLYPHS.len() + 2;

    /// The choice that is `icon`: none for a picture.
    fn position(icon: Option<&WorkspaceIcon>) -> Option<usize> {
        match icon {
            None => Some(0),
            Some(WorkspaceIcon::Dot) => Some(1),
            Some(WorkspaceIcon::Glyph(now)) => GLYPHS
                .iter()
                .position(|(name, _)| name == now)
                .map(|ix| ix + 2),
            Some(WorkspaceIcon::Picture(_)) => None,
        }
    }

    fn icon_at(ix: usize) -> Option<WorkspaceIcon> {
        if ix == 1 {
            return Some(WorkspaceIcon::Dot);
        }
        let (name, _) = GLYPHS.get(ix.checked_sub(2)?)?;
        Some(WorkspaceIcon::Glyph((*name).to_owned()))
    }

    fn pick(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.look.0 = Self::icon_at(ix);
        cx.notify();
    }

    /// The arrows, Home and End pick along the icons, as they do along the colors.
    fn pick_along(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) {
        if e.keystroke.modifiers.modified() {
            return;
        }
        let last = Self::CHOICES - 1;
        let now = Self::position(self.look.0.as_ref());
        let to = match (e.keystroke.key.as_str(), now) {
            ("left" | "right" | "up" | "down", None) | ("home", _) => 0,
            ("left", Some(at)) => at.saturating_sub(1),
            ("right", Some(at)) => (at + 1).min(last),
            ("up", Some(at)) => at.checked_sub(COLUMNS).unwrap_or(at),
            ("down", Some(at)) if at + COLUMNS <= last => at + COLUMNS,
            ("down", Some(at)) => at,
            ("end", _) => last,
            _ => return,
        };
        cx.stop_propagation();
        self.pick(to, cx);
    }

    /// The choice `ix`; `held`: the keyboard is on the icons, and a ring shows it (`ring`).
    fn render_choice(
        &self,
        ix: usize,
        (held, ring): (bool, bool),
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let picked = Self::position(self.look.0.as_ref()) == Some(ix);
        let at = picked || (ix == 0 && Self::position(self.look.0.as_ref()).is_none());
        let color = theme::tag(self.look.1);
        let ink = if picked { color } else { theme::text() };
        let (label, drawn) = match ix.checked_sub(2).and_then(|ix| GLYPHS.get(ix)) {
            Some((name, glyph)) => (
                workspace_icon::glyph_label(name),
                svg()
                    .path(glyph.path())
                    .flex_none()
                    .size(theme::scaled_px(17.))
                    .text_color(ink)
                    .into_any_element(),
            ),
            None if ix == 1 => (
                t!("tag.color").into_owned(),
                div()
                    .size(theme::s_12())
                    .rounded(theme::R_FULL)
                    .bg(ink)
                    .into_any_element(),
            ),
            None => (
                t!("workspaces.icon_letter").into_owned(),
                div()
                    .text_size(theme::fs_14())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(ink)
                    .child(workspace_icon::letter(&clean_name(
                        self.name.read(cx).text(),
                    )))
                    .into_any_element(),
            ),
        };
        div()
            .id(("icon-choice", ix))
            .debug_selector(move || format!("icon-choice-{ix}"))
            .a11y(gpui::Role::RadioButton, SharedString::from(label.clone()))
            .aria_toggled(crate::a11y::toggled(picked))
            .when(
                held && at,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .when(ring && at, |d| d.shadow(theme::focus_ring()))
            .tooltip(crate::workspace::tooltip(label))
            .flex_1()
            .h(theme::h_ctl())
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(picked, |d| d.bg(gpui::Rgba { a: 0.17, ..color }))
            .when(!picked, |d| d.hover(|s| s.bg(theme::wash())))
            .child(drawn)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick(ix, cx)))
    }

    fn render_icons(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let held = self.icons.is_focused(window);
        let ring = held && window.last_input_was_keyboard();
        let rows = (0..Self::CHOICES).step_by(COLUMNS).map(|start| {
            // The last row's cells are as wide as the others'.
            div().flex().children((start..start + COLUMNS).map(|ix| {
                if ix < Self::CHOICES {
                    self.render_choice(ix, (held, ring), cx).into_any_element()
                } else {
                    div().flex_1().into_any_element()
                }
            }))
        });
        div()
            .id("icon-choices")
            .a11y(gpui::Role::RadioGroup, t!("sidebar.change_icon"))
            .track_focus(&self.icons)
            .key_stop_plain()
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| this.pick_along(e, cx)))
            // Enter is done, as in the name; Space takes the first in place of a picture.
            .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                let ClickEvent::Keyboard(key) = e else {
                    return;
                };
                if key.button == gpui::KeyboardButton::Enter {
                    this.done(cx);
                } else if Self::position(this.look.0.as_ref()).is_none() {
                    this.pick(0, cx);
                }
            }))
            .flex()
            .flex_col()
            .children(rows)
            .into_any_element()
    }

    /// The colors. A picture has its own: they are faint then, and can't be picked.
    fn render_colors(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let pick: OnPick = Rc::new(move |pick, _, cx| {
            let _ = this.update(cx, |this, cx| {
                match pick {
                    Pick::Color(color) => this.look.1 = color,
                    Pick::Hues => this.hues = !this.hues,
                }
                cx.notify();
            });
        });
        let picture = matches!(self.look.0, Some(WorkspaceIcon::Picture(_)));
        let row = color_row(
            self.look.1,
            self.hues && !picture,
            (!picture).then_some(&self.colors),
            window,
            &pick,
        );
        div()
            .relative()
            .child(div().when(picture, |d| d.opacity(0.35)).child(row))
            .when(picture, |d| d.child(div().absolute().inset_0().occlude()))
            .into_any_element()
    }

    /// The colors, the icons and the file, which scroll in a window too low for them.
    fn render_choices(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let picture = matches!(self.look.0, Some(WorkspaceIcon::Picture(_)));
        let file = t!("workspaces.icon_file");
        div()
            .id("workspace-card-choices")
            .debug_selector(|| "workspace-card-choices".to_owned())
            .flex_initial()
            .min_h_0()
            .overflow_y_scroll()
            // The rings are drawn outside what they are around.
            .px(theme::s_2())
            .mx(-theme::s_2())
            .pb(theme::s_2())
            .pt(theme::s_8())
            .border_t_1()
            .border_color(theme::line())
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(self.render_colors(window, cx))
            .child(self.render_icons(window, cx))
            .child(
                div()
                    .id("workspace-card-file")
                    .debug_selector(|| "workspace-card-file".to_owned())
                    .a11y_button(file.clone())

                    .key_stop()
                    .flex_none()
                    .h(theme::h_ctl_md())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .when(picture, |d| d.bg(theme::selection()))
                    .when(!picture, |d| d.hover(|s| s.bg(theme::wash())))
                    .child(
                        svg()
                            .path(Icon::Folder.path())
                            .flex_none()
                            .size(theme::icon())
                            .text_color(theme::text()),
                    )
                    .child(div().min_w_0().truncate().child(file.into_owned()))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(CardEvent::File))),
            )
            .into_any_element()
    }

    // --- The card ---

    /// The icon as it will be: a click unfolds the choices, as the small corner says.
    fn render_icon(&self, cx: &Context<Self>) -> AnyElement {
        let name = clean_name(self.name.read(cx).text());
        let (icon, color) = &self.look;
        let label = t!("sidebar.change_icon").into_owned();
        div()
            .id("workspace-card-icon")
            .debug_selector(|| "workspace-card-icon".to_owned())
            .a11y_button(label.clone())
            .a11y_open_close(self.unfolded, cx.entity().downgrade(), Self::unfold)
            .key_stop()
            .tooltip(crate::workspace::tooltip(label))
            .relative()
            .flex_none()
            .size(theme::scaled_px(40.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(self.unfolded, |d| d.bg(theme::wash()))
            .hover(|s| s.bg(theme::wash()))
            .child(workspace_icon::draw(
                &name,
                icon.as_ref(),
                *color,
                theme::scaled_px(27.),
            ))
            .child(
                svg()
                    .path(Icon::Corner.path())
                    .absolute()
                    .right(theme::s_2())
                    .bottom(theme::s_2())
                    .size(theme::s_8())
                    .text_color(theme::text_muted()),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.unfold(window, cx)))
            .into_any_element()
    }

    /// What is under the name: what a new workspace has, or that another has the name.
    fn render_line(&self, unfit: Option<Unfit>) -> Option<AnyElement> {
        if unfit == Some(Unfit::Taken) {
            let text = t!("workspaces.name_taken").into_owned();
            // Read out as it appears: a screen reader hears why the button went.
            return Some(
                div()
                    .id("workspace-card-taken")
                    .a11y_live(gpui::Role::Alert, text.clone())
                    .flex_none()
                    .child(crate::components::error_line(text))
                    .into_any_element(),
            );
        }
        self.keeps().map(|text| {
            div()
                .flex_none()
                .px(theme::s_2())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(text)
                .into_any_element()
        })
    }

    /// What a new workspace has.
    fn keeps(&self) -> Option<String> {
        (self.is_new()).then(|| tn!("workspaces.keeps_tabs", self.tabs).into_owned())
    }

    fn render_buttons(&self, unfit: Option<Unfit>, cx: &Context<Self>) -> AnyElement {
        let done = if self.is_new() {
            t!("workspaces.create")
        } else {
            t!("layout.done")
        };
        div()
            .key_context(crate::components::dialog::BUTTONS_CONTEXT)
            .flex_none()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap(theme::s_6())
            .child(
                Button::new("workspace-card-cancel", t!("confirm.cancel").into_owned())
                    .variant(ButtonVariant::Quiet)
                    .size(ButtonSize::Regular)
                    .key_stop()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
            )
            .child(
                Button::new("workspace-card-done", done.into_owned())
                    .variant(ButtonVariant::Primary)
                    .size(ButtonSize::Regular)
                    .key_stop()
                    .disabled(unfit.is_some())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.done(cx))),
            )
            .into_any_element()
    }

    fn label(&self) -> String {
        match self.what {
            For::New => t!("workspaces.save_these"),
            For::Rename(_) => t!("workspaces.rename"),
            For::Icon(_) => t!("sidebar.change_icon"),
        }
        .into_owned()
    }
}

impl Render for WorkspaceCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if let Some(next) = self.focus_next.take() {
            window.focus(&next, cx);
        }
        let view = window.viewport_size();
        let margin = theme::s_8();
        let gap = theme::s_6();
        let top = view.height - self.from_bottom;
        // Which of its corners is where, and which way it comes from.
        let (corner, at, from) = match self.at {
            CardAt::Above(row) => (
                gpui::Anchor::BottomLeft,
                point(row.left(), top - gap),
                motion::SLIDE,
            ),
            CardAt::Beside(button) => (
                gpui::Anchor::BottomLeft,
                point(button.right() + gap, top + button.size.height),
                motion::SLIDE,
            ),
            CardAt::Below(button) => (
                gpui::Anchor::TopLeft,
                point(button.left(), button.bottom() + gap),
                -motion::NUDGE,
            ),
        };
        let unfit = self.fit_name(cx).err();
        let card = div()
            .id("workspace-card")
            .debug_selector(|| "workspace-card".to_owned())
            .a11y(gpui::Role::Dialog, self.label())
            .when_some(
                self.keeps(),
                gpui::StatefulInteractiveElement::aria_description,
            )
            .key_context(CONTEXT)
            .track_focus(&self.scope)
            .on_action(cx.listener(|this, _: &CardNext, window, cx| {
                crate::keynav::next_within(&this.scope, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CardPrev, window, cx| {
                crate::keynav::prev_within(&this.scope, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CardClose, _, cx| this.close(cx)))
            .occlude()
            .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                // On what opened it the click closes it.
                if !this.opener.is_some_and(|b| b.contains(&e.position)) {
                    this.left(cx);
                }
            }))
            .w(theme::width_for_text(264.))
            .max_w(view.width - margin * 2.)
            .max_h(view.height - margin * 2.)
            .p(theme::s_12())
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(self.render_icon(cx))
                    .child(
                        crate::components::field(&self.name, window, cx)
                            .debug_selector(|| "workspace-card-name".to_owned())
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .when(self.unfolded, |d| d.child(self.render_choices(window, cx)))
            .children(self.render_line(unfit))
            .child(self.render_buttons(unfit, cx));
        let card = if self.leaving {
            motion::leave(card, "workspace-card-leave", 0., from)
        } else {
            motion::appear(card, "workspace-card-appear", 0., from)
        };
        gpui::deferred(
            gpui::anchored()
                .position(at)
                .anchor(corner)
                .snap_to_window_with_margin(margin)
                .child(card),
        )
        .with_priority(1)
    }
}

impl Workspace {
    /// "+": the card for a new workspace; again, it closes.
    pub(crate) fn toggle_new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.saved.open_card().filter(|card| card.read(cx).is_new()) {
            Some(card) => card.update(cx, WorkspaceCard::close),
            None => self.open_workspace_card(For::New, window, cx),
        }
    }

    /// Opens the card `what` is done on, in place of one that is open.
    pub(in crate::workspace) fn open_workspace_card(
        &mut self,
        what: For,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = WorkspaceStore::global(cx).read(cx).workspaces();
        let (name, look, tabs) = if let Some(name) = what.of() {
            let Some(saved) = store.get(name) else {
                return;
            };
            let look = (saved.icon.clone(), saved.color());
            (saved.name.clone(), look, saved.tabs.len())
        } else {
            let tabs = self.workspace_snapshot(cx).tabs.len();
            let name = store.free_name(&clean_name(&self.name_from_tabs(tabs, cx)));
            (name, (None, store.free_color()), tabs)
        };
        let (at, plus) = self.card_place(window, cx);
        // Now, or it would give the keyboard back to what the last one was opened from.
        self.saved.card_return = self.keys_before_menu(window, cx);
        // The full sidebar open over the collapsed one stays, with what the card is at.
        if self.sidebar.read(cx).peek.is_open() {
            self.rename_peek(cx);
        }
        let opening = Opening {
            at,
            opener: plus.filter(|_| what == For::New),
            name,
            look,
            tabs,
        };
        let card = cx.new(|cx| WorkspaceCard::new(what.clone(), opening, window, cx));
        let events = cx.subscribe_in(&card, window, move |this, card, event, window, cx| {
            match event {
                CardEvent::File => {
                    this.choose_card_icon(card.downgrade(), window, cx);
                    return;
                }
                CardEvent::Done { name, look } => match what.of() {
                    Some(from) => this.change_workspace(from, name, look, cx),
                    None => this.make_workspace(name, look, cx),
                },
                CardEvent::Closed { keep } => {
                    if let (Some(name), Some(look)) = (what.of(), keep) {
                        this.set_workspace_look(name, look.clone(), cx);
                    }
                    motion::Leaving::start(
                        this,
                        card.clone(),
                        |this| &mut this.saved.card_closing,
                        cx,
                    );
                }
            }
            this.card_done_with(card, window, cx);
        });
        self.saved.set_card(card, events);
        cx.notify();
    }

    /// The `card` closed: the keyboard goes back to the sidebar if it was opened from there with
    /// it, else to the folder, unless it went somewhere already.
    fn card_done_with(
        &mut self,
        card: &Entity<WorkspaceCard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saved.drop_card(card);
        self.end_rename_peek(cx);
        let back = self.saved.card_return.take();
        if card.read(cx).has_keys(window, cx) || window.focused(cx).is_none() {
            let sidebar = self.sidebar.read(cx).focus.clone();
            let shown = !theme::sidebar_collapsed() && !theme::sidebar_gone();
            if shown && back.is_some_and(|back| back == sidebar) {
                window.focus(&sidebar, cx);
            } else {
                self.focus_active(window, cx);
            }
        }
        cx.notify();
    }

    /// Whether the card for a new workspace is open.
    pub(super) fn making_workspace(&self, cx: &App) -> bool {
        (self.saved.open_card()).is_some_and(|card| card.read(cx).is_new())
    }

    /// What a card opens at, and where "+" is: over the bottom row, beside the collapsed
    /// sidebar's "+", or under the title row's button where there is no sidebar.
    fn card_place(&self, window: &Window, cx: &App) -> (CardAt, Option<Bounds<Pixels>>) {
        if theme::sidebar_gone()
            && let Some(button) = self.saved.title_button.get()
        {
            return (CardAt::Below(button), None);
        }
        let sidebar = self.sidebar.read(cx);
        let plus = sidebar.foot_plus.get();
        let at = match (sidebar.foot_row.get(), plus) {
            (Some(row), _) => CardAt::Above(row),
            (None, Some(plus)) => CardAt::Beside(plus),
            (None, None) => CardAt::Above(Self::foot_corner(window)),
        };
        (at, plus)
    }

    /// The icon on the `card` from a file chosen in Windows' dialog.
    fn choose_card_icon(
        &self,
        card: gpui::WeakEntity<WorkspaceCard>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let request = crate::shell::PickRequest {
            folders: false,
            title: t!("sidebar.icon_pick_title").into_owned(),
            filter_name: t!("sidebar.icon_filter").into_owned(),
            patterns: crate::media::chosen::PATTERNS.to_owned(),
            folder: None,
        };
        let shell = &self.services.shell;
        crate::pick_file::pick_file(shell, request, window, cx, move |this, file, cx| {
            this.read_icon(file, cx, move |_, icon, cx| {
                let _ = card.update(cx, |card, cx| card.set_icon(icon, cx));
            });
        });
    }

    /// The open tabs are the workspace `name` from now on, whose icon comes into the bottom row.
    fn make_workspace(&mut self, name: &str, look: &Look, cx: &mut Context<Self>) {
        let now = self.workspace_snapshot(cx);
        let made = WorkspaceStore::global(cx).update(cx, |store, cx| {
            store.update(
                |w| {
                    let made = w.save_window(name, &now)?;
                    w.change(&made, |saved| saved.set_look(look.clone()));
                    Ok::<_, crate::saved_workspaces::NameProblem>(made)
                },
                cx,
            )
        });
        if let Ok(name) = made {
            self.show_as(name.clone());
            Self::only_window_showing(&name, true, cx);
            self.sidebar.update(cx, |sidebar, _| sidebar.arrive(name));
        }
    }

    /// The workspace `from` is called `to` and looks like `look` from now on.
    fn change_workspace(&mut self, from: &str, to: &str, look: &Look, cx: &mut Context<Self>) {
        let named = WorkspaceStore::global(cx).update(cx, |store, cx| {
            let same = store.workspaces().get(from).is_some_and(|w| w.name == to);
            (!same).then(|| store.update(|w| w.rename(from, to), cx))
        });
        match named {
            Some(Ok(to)) => self.workspace_renamed(from, &to, cx),
            Some(Err(_)) => return,
            None => {}
        }
        self.set_workspace_look(to, look.clone(), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each choice is the icon it stands for, the letter and the dot first.
    #[test]
    fn each_choice_is_its_icon() {
        for ix in 0..WorkspaceCard::CHOICES {
            let icon = WorkspaceCard::icon_at(ix);
            assert_eq!(WorkspaceCard::position(icon.as_ref()), Some(ix), "{icon:?}");
        }
        assert_eq!(WorkspaceCard::icon_at(0), None);
        assert_eq!(WorkspaceCard::icon_at(1), Some(WorkspaceIcon::Dot));
        assert_eq!(WorkspaceCard::icon_at(WorkspaceCard::CHOICES), None);
    }
}
