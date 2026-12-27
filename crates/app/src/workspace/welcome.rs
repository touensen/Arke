// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The welcome page: on the very first run it is the first tab, with nothing to do but go through
//! it, or press Get started right away; the tab then turns into Home in place. The page itself,
//! its four steps and what they set, is `welcome/page.rs`; here is the tab that shows it.
//!
//! The page opens by itself only on a first run (no settings file); someone who updates doesn't
//! get it, What's new mentions it once instead. It opens again in a tab of its own from
//! Settings › About, the command palette and that What's new entry; there Get started (or Esc,
//! or Back) closes the tab and goes back to the one it was opened from.

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, Global,
    Subscription, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::pages::Owner;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::{Settings, SettingsStore};
use crate::theme;

mod page;
mod preview;

use page::{WelcomeEvent, WelcomePage};

/// The settings as they are now.
fn current(cx: &App) -> Option<&Settings> {
    SettingsStore::try_global(cx).map(|store| &store.read(cx).settings)
}

fn set(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
}

/// Whether the Start menu row is offered: not when the installer made its own shortcut.
fn offers_start_menu() -> bool {
    !crate::update::installed_by_setup()
}

/// The page was left without Get started: it isn't offered again, and nothing else changes.
fn mark_done(cx: &mut App) {
    set(cx, |s| {
        s.onboarding_done = true;
        s.start_menu_offered = true;
    });
}

// --- In the window: the tab that shows it, and the note after Get started ---

/// The page, with the tab that shows it.
pub(super) struct WelcomeView {
    view: Entity<WelcomePage>,
    /// Tab that owns the page.
    pub(super) owner: Owner,
    /// It opened over the first tab of a first run: Get started turns that tab into Home.
    in_place: bool,
    /// Where the keyboard was when it was opened by hand (see [`open_guide`]).
    back: Option<FocusHandle>,
    _events: Subscription,
}

/// Whether this process already decided about the first run's page (once, in the first window
/// that has the settings loaded).
struct WelcomeDecided;

impl Global for WelcomeDecided {}

/// Opens the welcome page again, in a tab of its own in `window` (the one it was asked from).
/// `back`: where the keyboard was, for when the page closes (see [`Workspace::close_welcome`]).
pub(crate) fn open_guide(back: Option<FocusHandle>, window: &Window, cx: &mut App) {
    let Some(Some(workspace)) = window.root::<Workspace>() else {
        return;
    };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |ws, cx| ws.open_welcome(false, back, window, cx));
    });
}

impl Workspace {
    /// Whether the active tab shows the welcome page.
    pub(super) fn welcome_open(&self) -> bool {
        self.pages
            .welcome
            .as_ref()
            .is_some_and(|p| self.shows(&p.owner))
    }

    /// Next's focus, while the active tab shows the page.
    pub(super) fn welcome_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.pages
            .welcome
            .as_ref()
            .filter(|p| self.shows(&p.owner))
            .map(|p| p.view.focus_handle(cx))
    }

    /// Opens the page: over the active tab on a first run (`first_run`), otherwise in a tab of
    /// its own, or the tab that has it already. The keyboard goes to Next.
    pub(super) fn open_welcome(
        &mut self,
        first_run: bool,
        back: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.pages.welcome.as_ref().map(|p| p.owner.clone());
        if self.go_to_page(existing.as_ref(), window, cx) {
            self.focus_active(window, cx);
            return;
        }
        let view = cx.new(WelcomePage::new);
        let events = cx.subscribe_in(&view, window, Self::on_welcome_event);
        if first_run {
            self.clear_pages_here();
        } else {
            self.open_page_tab(window, cx);
        }
        let owner = self.owner_here(!first_run, cx);
        self.pages.welcome = Some(WelcomeView {
            view,
            owner,
            in_place: first_run,
            back,
            _events: events,
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    fn on_welcome_event(
        &mut self,
        _: &Entity<WelcomePage>,
        event: &WelcomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WelcomeEvent::Started => self.welcome_started(window, cx),
            WelcomeEvent::Close => self.close_welcome(window, cx),
        }
    }

    /// Get started wrote the choices: on a first run the tab turns into Home in place, with a
    /// note on where the page is found again; opened by hand, its tab closes.
    fn welcome_started(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.pages.welcome.take() else {
            return;
        };
        if page.in_place && self.shows(&page.owner) {
            self.open_home_fresh(false, true, window, cx);
            self.pages.welcome_tip = true;
        } else {
            self.leave_welcome(page, window, cx);
        }
        cx.notify();
    }

    /// Esc, or Back in the sidebar: the page the active tab shows goes without changing anything
    /// (but that it isn't offered again).
    pub(super) fn close_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.welcome_open() {
            return;
        }
        let Some(page) = self.pages.welcome.take() else {
            return;
        };
        mark_done(cx);
        self.leave_welcome(page, window, cx);
    }

    /// Closes the page's tab if it was opened for it (the one it was opened from comes back),
    /// else shows the folder under it; the keyboard goes back where it was if that is still
    /// drawn (What's new's page), else to what the tab shows.
    fn leave_welcome(&mut self, page: WelcomeView, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_page(&page.owner, window, cx);
        // A control's own focus is gone once its tab was hidden: only a page's focus, which
        // stays, is worth going back to.
        if let Some(back) = page.back
            && self.page_focus(cx).as_ref() == Some(&back)
        {
            window.focus(&back, cx);
        }
    }

    /// Called before paint: the page goes once its tab is gone or has gone to another folder,
    /// which counts as leaving it, and rests while another tab is shown.
    pub(super) fn welcome_follow_navigation(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &self.pages.welcome else {
            return;
        };
        if !self.owner_alive(&page.owner, cx) {
            self.pages.welcome = None;
            mark_done(cx);
        } else if !self.shows(&page.owner) {
            page.view.clone().update(cx, |page, cx| page.rest(cx));
        }
    }

    /// Once per run, as soon as the settings are loaded: on a first run (no settings file yet),
    /// the page opens over the first tab, or in a tab of its own beside a folder the window was
    /// opened on, so Get started doesn't turn the folder asked for into Home.
    pub(super) fn welcome_on_startup(window: &Window, cx: &mut Context<Self>) {
        if cx.try_global::<WelcomeDecided>().is_some() {
            return;
        }
        let Some(store) = SettingsStore::try_global(cx) else {
            return;
        };
        let (loaded, due) = {
            let store = store.read(cx);
            (
                store.loaded,
                store.first_run && !store.settings.onboarding_done,
            )
        };
        if !loaded {
            return;
        }
        cx.set_global(WelcomeDecided);
        if due {
            // After this frame, so the start tab is in place first.
            cx.defer_in(window, |this, window, cx| {
                let over_start_tab = !this.opened_on_folder;
                this.open_welcome(over_start_tab, None, window, cx);
            });
        }
    }

    /// The welcome page for the content area, or `None` when the active tab doesn't show it.
    pub(super) fn render_welcome_page(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self
            .pages
            .welcome
            .as_ref()
            .filter(|p| self.shows(&p.owner))?;
        let top_bar = div()
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_2())
            .pr(theme::s_8())
            .children(Self::page_lead(cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .px(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Explorer.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .child(t!("onboarding.welcome").into_owned()),
                    ),
            )
            .child(super::drag_area("welcome-drag", cx).flex_1().h_full())
            .children(self.page_caption(window, cx));
        Some(
            div()
                .id("welcome-tab")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(top_bar)
                .children(self.tab_strip_under_bar(window, cx))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .mr(theme::paper_gap())
                        .mb(theme::paper_gap())
                        .rounded(theme::r_paper())
                        .bg(theme::paper())
                        .shadow(theme::elev_2())
                        .overflow_hidden()
                        .child(page.view.clone()),
                )
                .into_any_element(),
        )
    }

    /// After a first run's Get started: a note in the corner saying where the page is found
    /// again, until its × is clicked. Read out as it appears; it doesn't take the keyboard. An
    /// update's notice, which takes the same corner, goes first.
    pub(super) fn render_welcome_tip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.pages.welcome_tip || crate::update::UpdateState::has_news(cx) {
            return None;
        }
        Some(corner_note(
            "welcome-tip",
            t!("welcome.tip").into_owned(),
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.pages.welcome_tip = false;
                cx.notify();
            }),
        ))
    }

    /// Says that changes aren't saved while the settings file can't be read, until it is or the
    /// note's × is clicked. It goes before the other notes in its corner.
    pub(super) fn render_unsaved_note(cx: &mut Context<Self>) -> Option<AnyElement> {
        if !SettingsStore::global(cx).read(cx).unsaved_note {
            return None;
        }
        Some(corner_note(
            "unsaved-note",
            t!("settings.unsaved_note").into_owned(),
            |_, _, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.unsaved_note = false;
                    cx.notify();
                });
            },
        ))
    }
}

/// A note in the window's corner that `close` takes away. Read out as it appears; it doesn't take
/// the keyboard.
fn corner_note(
    id: &'static str,
    text: String,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let close =
        crate::components::IconButton::new((id, 0_usize), Icon::Close, t!("palette.hint_close"))
            .selector(format!("{id}-close"))
            .size(crate::components::IconButtonSize::Medium)
            .quiet()
            .into_div()
            .on_click(close);
    crate::motion::corner_card(
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_live(gpui::Role::Status, text.clone())
            .occlude()
            .w_full()
            .p(theme::s_16())
            .flex()
            .items_start()
            .gap(theme::s_12())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .text_size(theme::fs_13())
            .child(
                svg()
                    .path(Icon::Info.path())
                    .flex_none()
                    .mt(theme::s_2())
                    .size(theme::icon())
                    .text_color(theme::signal()),
            )
            .child(div().flex_1().min_w_0().child(text))
            .child(close)
            .with_animation((id, 1_usize), crate::motion::enter(), |el, t| {
                crate::motion::slide_in(el, t, 0., crate::motion::SLIDE)
            }),
    )
}

/// Whether What's new after an update offers the page: only the first time (it is recorded
/// here), and not to someone who has been through it.
pub(super) fn offer_once(cx: &mut App) -> bool {
    let offer = current(cx).is_some_and(|s| !s.onboarding_done && !s.onboarding_offered);
    if offer {
        set(cx, |s| s.onboarding_offered = true);
    }
    offer
}

/// The What's new entry for someone who updated and hasn't been through the page, or `None`.
/// The keyboard goes back to `page` when the welcome page closes (the entry is gone by then).
pub(super) fn whats_new_entry(page: FocusHandle, cx: &App) -> Option<AnyElement> {
    if current(cx).is_none_or(|s| s.onboarding_done) {
        return None;
    }
    let open = crate::components::Button::new(
        "whats-new-guide-open",
        t!("onboarding.whats_new_open").into_owned(),
    )
    .variant(crate::components::ButtonVariant::Primary)
    .key_stop()
    .on_click(move |_, window, cx| open_guide(Some(page.clone()), window, cx));
    Some(
        div()
            .id("whats-new-guide")
            .debug_selector(|| "whats-new-guide".to_owned())
            .p(theme::s_16())
            .flex()
            .items_center()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .border_1()
            .border_color(theme::signal_line())
            .bg(theme::signal_wash())
            .child(
                svg()
                    .path(Icon::Bolt.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(theme::signal()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .child(t!("onboarding.whats_new_title").into_owned()),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(t!("onboarding.whats_new_body").into_owned()),
                    ),
            )
            .child(open)
            .into_any_element(),
    )
}

#[cfg(test)]
impl SettingsStore {
    /// Pretends this is a first run (tests).
    pub(crate) fn set_first_run_for_test(&mut self, first_run: bool) {
        self.first_run = first_run;
        self.loaded = true;
    }
}
