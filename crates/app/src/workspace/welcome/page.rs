// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The welcome page itself: four steps, laid out like the highlights after an update
//! (`full_page.rs`), each with a picture beside it.
//!
//! 1. The way of working: Arke's own, or as in File Explorer, Total/Double Commander, Directory
//!    Opus/XYplorer or Finder, each a preset of existing settings (`onboarding.rs`).
//! 2. The look: theme, where the tabs go and the file icons, which change as they are picked, as
//!    in Settings.
//! 3. Opening folders in Arke: not at all (picked), folders from other apps, or Win+E as well,
//!    with keeping Arke running, the Start menu shortcut and starting with Windows. Nothing
//!    outside Arke is ticked unless the user ticks it.
//! 4. What Arke is most used for, each with a clip.
//!
//! The pictures of the first three are Arke drawn small, as the choices so far would have it
//! (`preview.rs`). Every choice is a value Settings has. Only the look applies as it is picked;
//! the preset and the folder handling wait for Get started, which writes them in one go through
//! the same settings as Settings › Integration (`follow_settings.rs` does the rest).
//!
//! From the keyboard: the keyboard is on Next when the page opens and stays on it, so Enter goes
//! through the steps and takes the values picked; Tab and Shift+Tab go through the controls, the
//! arrow keys through the choices of a group, and Esc leaves without changing anything.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::SystemTime;

use arke_core::Entry;
use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt as _, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    MouseButton, MouseDownEvent, NavigationDirection, Pixels, Size, Stateful, Subscription, Window,
    div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::super::full_page::{self, Layout, Lights, Player};
use super::super::settings_panel::{self as panel, OnPick, TileLook};
use super::preview::{self, Shape};
use super::{current, offers_start_menu, set};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonSize, ButtonVariant, Checkbox};
use crate::keynav::KeyStop as _;
use crate::onboarding::{Connect, Item, KEEP_TITLE, Source, Takeover};
use crate::settings::{DarkShade, FileIcons, Settings, TabLayout, ThemeMode};
use crate::theme::{self, OverLights};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Habits,
    Look,
    Connect,
    Know,
}

impl Step {
    const ALL: [Self; 4] = [Self::Habits, Self::Look, Self::Connect, Self::Know];

    /// Its name in the bottom row.
    fn name(self) -> Cow<'static, str> {
        match self {
            Self::Habits => t!("welcome.step_habits"),
            Self::Look => t!("welcome.sum_look"),
            Self::Connect => t!("welcome.sum_connect"),
            Self::Know => t!("welcome.step_know"),
        }
    }

    fn title(self) -> Cow<'static, str> {
        match self {
            Self::Habits => t!("onboarding.welcome"),
            Self::Look => t!("onboarding.look_title"),
            Self::Connect => t!("onboarding.connect_title"),
            Self::Know => t!("welcome.step_know"),
        }
    }

    fn lead(self) -> Cow<'static, str> {
        match self {
            Self::Habits => t!("welcome.lead"),
            Self::Look => t!("onboarding.look_desc"),
            Self::Connect => t!("welcome.connect_lead"),
            Self::Know => t!("welcome.know_lead"),
        }
    }

    /// Which of the pages' lights it is shown on.
    const fn lights(self) -> usize {
        match self {
            Self::Habits => 0,
            Self::Look => 2,
            Self::Connect => 1,
            Self::Know => 3,
        }
    }

    /// The step after it, or before it.
    fn beside(self, forward: bool) -> Option<Self> {
        let at = self as usize;
        let to = if forward { at + 1 } else { at.checked_sub(1)? };
        Self::ALL.get(to).copied()
    }
}

/// The ways of working: Arke's settings as they are (no preset), then the programs.
const SOURCES: [Option<Source>; 5] = [
    None,
    Some(Source::Explorer),
    Some(Source::Commander),
    Some(Source::Opus),
    Some(Source::Finder),
];

/// The themes, with their dark shades as themes of their own.
const THEMES: [(ThemeMode, Option<DarkShade>); 5] = [
    (ThemeMode::System, None),
    (ThemeMode::Light, None),
    (ThemeMode::Dark, Some(DarkShade::Black)),
    (ThemeMode::Dark, Some(DarkShade::Gray)),
    (ThemeMode::Dark, Some(DarkShade::Pure)),
];

const TABS: [TabLayout; 2] = [TabLayout::Vertical, TabLayout::Horizontal];
const FILE_ICONS: [FileIcons; 2] = [FileIcons::Arke, FileIcons::System];

/// Something the last step shows: its icon and the name of its clip in `assets/tour`.
struct Topic {
    icon: Icon,
    clip: &'static str,
}

const TOPICS: [Topic; 6] = [
    Topic {
        icon: Icon::Search,
        clip: "search",
    },
    Topic {
        icon: Icon::Split,
        clip: "split",
    },
    Topic {
        icon: Icon::Tag,
        clip: "tags",
    },
    Topic {
        icon: Icon::Workspaces,
        clip: "workspaces",
    },
    Topic {
        icon: Icon::Shelf,
        clip: "shelf",
    },
    Topic {
        icon: Icon::Menu,
        clip: "menu",
    },
];

impl Topic {
    /// Its name, and what it says once chosen.
    fn words(&self, cx: &App) -> (Cow<'static, str>, Cow<'static, str>) {
        match self.clip {
            "search" => (
                t!("welcome.know_search"),
                // Nothing where the user took its key away.
                crate::commands::key_now("focus_computer_search", cx)
                    .map_or_default(|keys| t!("welcome.know_search_text", keys = keys)),
            ),
            "split" => (t!("welcome.know_split"), t!("welcome.know_split_text")),
            "tags" => (t!("op.tags"), t!("welcome.know_tags_text")),
            "workspaces" => (t!("workspaces.title"), t!("welcome.know_workspaces_text")),
            "shelf" => (t!("shelf.title"), t!("welcome.know_shelf_text")),
            _ => (t!("welcome.know_menu"), t!("welcome.know_menu_text")),
        }
    }
}

/// Groups of choices, one Tab stop each.
#[derive(Clone, Copy)]
enum Group {
    Source,
    Theme,
    Tabs,
    Icons,
    Takeover,
}

const GROUPS: usize = 5;

/// The page's state: where it is, and what is picked, held until Get started.
pub(crate) struct WelcomePage {
    step: Step,
    /// The preset Get started applies; `None`: Arke's settings stay as they are.
    source: Option<Source>,
    /// What the presets set was all as it comes when the page opened: leaving it alone is Arke's
    /// own way of working, not one the user made.
    unchanged: bool,
    /// The tab position was picked here: it is set already, and the preset leaves it alone.
    tabs_picked: bool,
    /// The folder handling; `None` until changed (the settings' values).
    connect: Option<Connect>,
    /// The topic shown in the last step.
    topic: usize,
    /// Plays its clip, while that step is shown.
    player: Option<Entity<Player>>,
    /// The theme the page was last drawn in.
    dark: bool,
    lights: Lights,
    layout: Layout,
    /// The folder in the pictures of Arke.
    sample: Vec<Entry>,
    /// Counts the pictures that came in place of another, so each one fades in.
    turn: usize,
    /// The page's own focus, for a click beside its controls.
    focus: FocusHandle,
    /// Next's (Get started's in the last step): the keyboard starts there.
    next: FocusHandle,
    /// One per group ([`Group`]).
    groups: Vec<FocusHandle>,
    topic_focus: Vec<FocusHandle>,
    _redraw: Vec<Subscription>,
}

/// What the page asks of the window.
pub(crate) enum WelcomeEvent {
    /// Get started: the choices are written; the page goes.
    Started,
    /// Esc: the page goes without changing anything.
    Close,
}

impl EventEmitter<WelcomeEvent> for WelcomePage {}

impl Focusable for WelcomePage {
    /// Next: where the keyboard goes when the page shows.
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.next.clone()
    }
}

/// Whether `s` has everything the presets set as it comes.
fn as_it_comes(s: &Settings) -> bool {
    let fresh = Settings::default();
    SOURCES
        .into_iter()
        .flatten()
        .flat_map(Source::items)
        .all(|item| item.is_set(s) == item.is_set(&fresh))
}

impl WelcomePage {
    /// No preset is picked, on the first run too: going through without choosing keeps Arke's
    /// settings as they are.
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let mut redraw = crate::redraw::follow(crate::redraw::Stores::SETTINGS, cx);
        redraw.push(cx.on_release(|this, cx| this.lights.forget(cx)));
        let step = Step::Habits;
        Self {
            step,
            source: None,
            unchanged: current(cx).is_none_or(as_it_comes),
            tabs_picked: false,
            connect: None,
            topic: 0,
            player: None,
            dark: theme::is_dark(),
            lights: Lights::new("welcome-lights", step.lights()),
            layout: Layout::new(),
            sample: preview::sample(SystemTime::now()),
            turn: 0,
            focus: cx.focus_handle(),
            next: cx.focus_handle(),
            groups: (0..GROUPS)
                .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                .collect(),
            topic_focus: TOPICS.iter().map(|_| cx.focus_handle()).collect(),
            _redraw: redraw,
        }
    }

    /// Another tab is shown: nothing plays until this one is again.
    pub(super) fn rest(&self, cx: &mut App) {
        if let Some(player) = &self.player {
            player.update(cx, |player, cx| player.rest(cx));
        }
    }

    /// Shows `step`.
    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        if step == self.step {
            return;
        }
        self.step = step;
        self.turn += 1;
        self.lights.go(step.lights());
        self.layout.scroll.set_offset(point(px(0.), px(0.)));
        self.player = None;
        cx.notify();
    }

    /// The step after the one shown, or before it; the keyboard goes to Next, as the control it
    /// was on may be gone.
    fn turn_page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(step) = self.step.beside(forward) {
            self.go(step, cx);
            window.focus(&self.next, cx);
        }
    }

    /// The preset's settings Get started sets: all of them, but the tab position once it was
    /// picked here.
    fn preset_items(&self) -> impl Iterator<Item = Item> + use<> {
        let tabs_picked = self.tabs_picked;
        self.source
            .map_or(&[][..], Source::items)
            .iter()
            .copied()
            .filter(move |item| !(tabs_picked && matches!(item, Item::Tabs(_))))
    }

    /// What the pictures show: the settings, with the preset picked.
    fn shape(&self, s: &Settings) -> Shape {
        self.preset_items().fold(Shape::of(s), Shape::with)
    }

    /// The folder handling as it stands.
    fn connect_now(&self, s: &Settings) -> Connect {
        self.connect
            .unwrap_or_else(|| Connect::from_settings(s, offers_start_menu()))
    }

    fn change_connect(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Connect)) {
        let mut connect = match current(cx) {
            Some(s) => self.connect_now(s),
            None => self.connect_now(&Settings::default()),
        };
        let before = connect.takeover;
        f(&mut connect);
        if connect.takeover != before {
            self.turn += 1;
        }
        self.connect = Some(connect);
        cx.notify();
    }

    /// Get started: writes the preset and the folder handling in one go, as the switches in
    /// Settings would, and lets the workspace close the page.
    fn start(&self, cx: &mut Context<Self>) {
        let items: Vec<Item> = self.preset_items().collect();
        let connect = match current(cx) {
            Some(s) => self.connect_now(s),
            None => self.connect_now(&Settings::default()),
        };
        set(cx, move |s| {
            for item in &items {
                item.apply(s);
            }
            connect.apply(s);
            s.onboarding_done = true;
            // As "Not now" on the old first-run card: the shortcut was offered.
            s.start_menu_offered = true;
        });
        cx.emit(WelcomeEvent::Started);
    }

    /// Whether the keyboard is on the page.
    fn has_keys(&self, window: &Window, cx: &App) -> bool {
        // A control that isn't drawn yet isn't known to be inside the page.
        self.focus.contains_focused(window, cx)
            || self.next.is_focused(window)
            || self.topic_focus.iter().any(|h| h.is_focused(window))
    }

    fn on_key(e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        match e.keystroke.key.as_str() {
            "escape" if !m.modified() => cx.emit(WelcomeEvent::Close),
            "tab" if !(m.control || m.alt || m.platform) => {
                if m.shift {
                    crate::keynav::prev(window, cx);
                } else {
                    crate::keynav::next(window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The focus of a group, and which of its choices has the keyboard.
    fn held(&self, group: Group, window: &Window) -> (FocusHandle, panel::Held) {
        let focus = self.groups[group as usize].clone();
        let focused = focus.is_focused(window);
        let keys = focused && window.last_input_was_keyboard();
        (focus, (focused, keys))
    }

    // --- The steps ---

    fn habits(&self, ink: &OverLights, window: &Window, cx: &Context<Self>) -> AnyElement {
        let (focus, held) = self.held(Group::Source, window);
        let page = cx.weak_entity();
        let on_pick: Vec<OnPick> = SOURCES
            .iter()
            .map(|&source| -> OnPick {
                let page = page.clone();
                Rc::new(move |cx: &mut App| {
                    let _ = page.update(cx, |p, cx| {
                        if p.source != source {
                            p.source = source;
                            p.turn += 1;
                            cx.notify();
                        }
                    });
                })
            })
            .collect();
        let rows = SOURCES
            .iter()
            .enumerate()
            .map(|(ix, &source)| {
                option_row(
                    ("welcome-source", ix),
                    self.source_words(source),
                    self.source == source,
                    held,
                    Rc::clone(&on_pick[ix]),
                    ink,
                )
            })
            .collect();
        let at = SOURCES.iter().position(|s| *s == self.source);
        column(panel::radio_group_with(
            "welcome-sources",
            t!("welcome.step_habits"),
            &focus,
            on_pick,
            at,
            rows,
        ))
    }

    /// A way of working's name, and what is most different about it.
    fn source_words(&self, source: Option<Source>) -> (Cow<'static, str>, Cow<'static, str>) {
        match source {
            None if self.unchanged => (t!("welcome.source_arke"), t!("welcome.source_arke_desc")),
            None => (t!("welcome.source_now"), t!("welcome.source_keep")),
            Some(source) => (
                source.label(),
                match source {
                    Source::Explorer => t!("welcome.source_explorer_desc"),
                    Source::Commander => t!("welcome.source_commander_desc"),
                    Source::Opus => t!("welcome.source_opus_desc"),
                    Source::Finder => t!("welcome.source_finder_desc"),
                },
            ),
        }
    }

    fn look(
        &self,
        s: &Settings,
        ink: &OverLights,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        // Picked here, it applies at once like the rest of the look, and the preset's own tab
        // position gives way to it.
        let page = cx.weak_entity();
        let tabs_picks: Vec<OnPick> = TABS
            .iter()
            .map(|&layout| -> OnPick {
                let page = page.clone();
                Rc::new(move |cx: &mut App| {
                    set(cx, |s| s.tab_layout = layout);
                    let _ = page.update(cx, |p, cx| {
                        p.tabs_picked = true;
                        cx.notify();
                    });
                })
            })
            .collect();
        let tabs = self.cards(
            ("welcome-tabs", Group::Tabs, t!("settings.tabs")),
            [t!("settings.tabs_side"), t!("settings.tabs_top")],
            TABS.iter().position(|t| *t == self.shape(s).tabs),
            tabs_picks,
            [Icon::TabsSide, Icon::TabsTop].map(|icon| {
                svg()
                    .path(icon.path())
                    .flex_none()
                    .size(theme::scaled_px(20.))
                    .text_color(ink.text)
                    .into_any_element()
            }),
            window,
            ink,
        );
        let icon_picks: Vec<OnPick> = FILE_ICONS
            .iter()
            .map(|&icons| -> OnPick { Rc::new(move |cx| set(cx, |s| s.file_icons = icons)) })
            .collect();
        let icons = self.cards(
            ("welcome-icons", Group::Icons, t!("settings.file_icons")),
            // The app's name, the same in every language.
            [Cow::Borrowed("Arke"), t!("settings.file_icons_system")],
            FILE_ICONS.iter().position(|i| *i == s.file_icons),
            icon_picks,
            FILE_ICONS.map(icon_samples),
            window,
            ink,
        );
        div()
            .flex()
            .flex_col()
            .gap(theme::s_20())
            .child(labelled(
                t!("settings.theme"),
                self.themes(s, ink, window),
                ink,
            ))
            .child(labelled(t!("settings.tabs"), tabs, ink))
            .child(labelled(t!("settings.file_icons"), icons, ink))
            .into_any_element()
    }

    /// The themes, each a small picture over its name.
    fn themes(&self, s: &Settings, ink: &OverLights, window: &Window) -> AnyElement {
        let (focus, (focused, keys)) = self.held(Group::Theme, window);
        let is = |(mode, shade): (ThemeMode, Option<DarkShade>)| {
            s.theme == mode && shade.is_none_or(|shade| s.dark_shade == shade)
        };
        let picks: Vec<OnPick> = THEMES
            .iter()
            .map(|&(mode, shade)| -> OnPick {
                Rc::new(move |cx: &mut App| {
                    set(cx, |s| {
                        s.theme = mode;
                        if let Some(shade) = shade {
                            s.dark_shade = shade;
                        }
                    });
                })
            })
            .collect();
        let tiles = THEMES
            .iter()
            .enumerate()
            .map(|(ix, &theme)| {
                let on = is(theme);
                let name = theme_name(theme).into_owned();
                let on_pick = Rc::clone(&picks[ix]);
                div()
                    .id(("welcome-theme", ix))
                    .debug_selector(move || format!("welcome-theme-{ix}"))
                    .a11y_lazy(gpui::Role::RadioButton, || name.clone())
                    .aria_toggled(crate::a11y::toggled(on))
                    .when(
                        focused && on,
                        gpui::StatefulInteractiveElement::aria_active_descendant,
                    )
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .cursor_pointer()
                    .child(
                        // The ring around the one picked is always there, clear on the others,
                        // so nothing moves.
                        div()
                            .p(px(2.))
                            .rounded(theme::r_8())
                            .border_2()
                            .border_color(if on && keys {
                                ink.text
                            } else if on {
                                theme::signal()
                            } else {
                                theme::clear()
                            })
                            .child(theme_picture(theme, s.dark_shade)),
                    )
                    .child(
                        // As wide as there is room, small and never bold: a long word
                        // ("Ciemnoszary") would break in the middle.
                        div()
                            .mx(theme::scaled_px(-3.))
                            .text_center()
                            .text_size(theme::fs_11())
                            .line_clamp(2)
                            .text_color(if on { ink.text } else { ink.soft })
                            .child(name),
                    )
                    .on_click(move |_, _, cx| on_pick(cx))
                    .into_any_element()
            })
            .collect();
        let at = THEMES.iter().position(|theme| is(*theme));
        panel::radio_group_with(
            "welcome-themes",
            t!("settings.theme"),
            &focus,
            picks,
            at,
            tiles,
        )
        .flex_nowrap()
        .gap(theme::s_4())
        .into_any_element()
    }

    /// Two choices side by side, each a picture and its name.
    fn cards(
        &self,
        (id, group, label): (&'static str, Group, Cow<'static, str>),
        names: [Cow<'static, str>; 2],
        at: Option<usize>,
        picks: Vec<OnPick>,
        leads: [AnyElement; 2],
        window: &Window,
        ink: &OverLights,
    ) -> AnyElement {
        let (focus, (focused, keys)) = self.held(group, window);
        let cards = names
            .into_iter()
            .zip(leads)
            .enumerate()
            .map(|(ix, (name, lead))| {
                let on = at == Some(ix);
                let name = name.into_owned();
                let on_pick = Rc::clone(&picks[ix]);
                let (fill, line) = (ink.on, ink.soft);
                div()
                    .id((id, ix))
                    .debug_selector(move || format!("{id}-{ix}"))
                    .a11y_lazy(gpui::Role::RadioButton, || name.clone())
                    .aria_toggled(crate::a11y::toggled(on))
                    .when(
                        focused && on,
                        gpui::StatefulInteractiveElement::aria_active_descendant,
                    )
                    .flex_1()
                    .min_w_0()
                    .px(theme::s_12())
                    .py(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .border_2()
                    .border_color(if on { theme::signal() } else { ink.line })
                    .bg(fill)
                    .cursor_pointer()
                    .when(!on, |d| d.hover(move |s| s.border_color(line)))
                    .when(on && keys, |d| d.shadow(theme::focus_ring()))
                    .child(lead)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_13())
                            .text_color(ink.text)
                            .when(on, |d| d.font_weight(theme::FW_STRONG))
                            .child(name),
                    )
                    .on_click(move |_, _, cx| on_pick(cx))
                    .into_any_element()
            })
            .collect();
        panel::radio_group_with(id, label, &focus, picks, at, cards)
            .flex_nowrap()
            .into_any_element()
    }

    /// Who opens folders, then keeping Arke running, the Start menu and starting with Windows.
    fn connect(
        &self,
        s: &Settings,
        ink: &OverLights,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let connect = self.connect_now(s);
        let (focus, held) = self.held(Group::Takeover, window);
        let page = cx.weak_entity();
        let options = Takeover::OFFERED;
        let on_pick: Vec<OnPick> = options
            .iter()
            .map(|&takeover| -> OnPick {
                let page = page.clone();
                Rc::new(move |cx: &mut App| {
                    let _ = page.update(cx, |p, cx| {
                        p.change_connect(cx, |c| c.takeover = takeover);
                    });
                })
            })
            .collect();
        let rows = options
            .iter()
            .enumerate()
            .map(|(ix, &takeover)| {
                option_row(
                    ("welcome-takeover", ix),
                    takeover_words(takeover),
                    connect.takeover == takeover,
                    held,
                    Rc::clone(&on_pick[ix]),
                    ink,
                )
            })
            .collect();
        let at = options.iter().position(|t| *t == connect.takeover);
        let group = column(panel::radio_group_with(
            "welcome-takeovers",
            t!("onboarding.connect_title"),
            &focus,
            on_pick,
            at,
            rows,
        ));
        // Opening folders in Arke needs it running: the box stays ticked.
        let needed = connect.takeover.needs_background();
        let check = |id: &'static str,
                     name: Cow<'static, str>,
                     line: Option<Cow<'static, str>>,
                     on: bool,
                     toggle: fn(&mut Connect)| {
            let page = page.clone();
            check_row(id, name, line, on, ink, move |cx| {
                let _ = page.update(cx, |p, cx| p.change_connect(cx, toggle));
            })
        };
        let checks = div()
            .px(theme::s_16())
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(check(
                "welcome-keep-running",
                t!("settings.keep_running"),
                Some(if needed {
                    t!("onboarding.background_needed")
                } else {
                    t!("welcome.background_faster")
                }),
                connect.background(),
                |c| {
                    if !c.takeover.needs_background() {
                        c.keep_running = !c.keep_running;
                    }
                },
            ))
            .children(connect.start_menu.map(|on| {
                check(
                    "welcome-start-menu",
                    t!(panel::START_MENU_TITLE),
                    None,
                    on,
                    |c| c.start_menu = c.start_menu.map(|on| !on),
                )
            }))
            .child(check(
                "welcome-autostart",
                t!(panel::AUTOSTART_TITLE),
                None,
                connect.autostart,
                |c| c.autostart = !c.autostart,
            ));
        div()
            .flex()
            .flex_col()
            .child(group)
            .child(
                div()
                    .h(px(1.))
                    .mx(theme::s_16())
                    .my(theme::s_12())
                    .bg(ink.line),
            )
            .child(checks)
            .into_any_element()
    }

    /// What Arke is most used for; the one chosen says how, with its clip beside.
    fn know(&self, ink: &OverLights, cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<_> = (0..TOPICS.len()).map(|n| self.topic(n, ink, cx)).collect();
        div()
            .id("welcome-topics")
            .a11y(gpui::Role::TabList, t!("welcome.step_know").into_owned())
            .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                let many = TOPICS.len();
                let to = match e.keystroke.key.as_str() {
                    "up" | "left" => (this.topic + many - 1) % many,
                    "down" | "right" => (this.topic + 1) % many,
                    "home" => 0,
                    "end" => many - 1,
                    _ => return,
                };
                this.show_topic(to, cx);
                crate::keynav::focus(&this.topic_focus[to].clone(), window, cx);
                cx.stop_propagation();
            }))
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .children(rows)
            .into_any_element()
    }

    fn topic(&self, n: usize, ink: &OverLights, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = n == self.topic;
        let (name, text) = TOPICS[n].words(cx);
        let (name, text) = (name.into_owned(), text.into_owned());
        let described = text.clone();
        full_page::choice(("welcome-topic", n), on, ink)
            .debug_selector(move || format!("welcome-topic-{n}"))
            .a11y(gpui::Role::Tab, name.clone())
            .aria_selected(on)
            .a11y_node(move |node| {
                node.set_description(described);
                node.set_position_in_set(n + 1);
                node.set_size_of_set(TOPICS.len());
            })
            .track_focus(&self.topic_focus[n].clone().tab_stop(on))
            .key_stop()
            .child(
                svg()
                    .path(TOPICS[n].icon.path())
                    .flex_none()
                    .size(theme::width_for_text(20.))
                    .text_color(if on { theme::signal() } else { ink.soft }),
            )
            .child(words(
                name,
                on.then_some(text),
                if on { ink.text } else { ink.soft },
                ink,
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_topic(n, cx);
                window.focus(&this.topic_focus[n], cx);
            }))
    }

    fn show_topic(&mut self, topic: usize, cx: &mut Context<Self>) {
        if topic == self.topic {
            return;
        }
        self.topic = topic;
        self.show_clip(cx);
        cx.notify();
    }

    /// Plays the clip of the topic chosen in place of the one shown.
    fn show_clip(&self, cx: &mut Context<Self>) {
        if let Some(player) = &self.player
            && let Some(clip) = crate::whats_new::tour_clip(TOPICS[self.topic].clip)
        {
            let clip = clip.of(self.dark);
            player.update(cx, |player, cx| player.show(clip, cx));
        }
    }

    // --- The page ---

    /// The step's title, its line and its choices.
    fn words(&self, ink: &OverLights, window: &Window, cx: &mut Context<Self>) -> Div {
        let default;
        let body = match self.step {
            Step::Know => self.know(ink, cx),
            step => {
                let s = if let Some(s) = current(cx) {
                    s
                } else {
                    default = Settings::default();
                    &default
                };
                match step {
                    Step::Look => self.look(s, ink, window, cx),
                    Step::Connect => self.connect(s, ink, window, cx),
                    Step::Habits | Step::Know => self.habits(ink, window, cx),
                }
            }
        };
        div()
            .flex()
            .flex_col()
            .child(full_page::title(
                "welcome-title",
                self.step.title().into_owned(),
                ink,
            ))
            .child(full_page::lead(
                "welcome-lead",
                self.step.lead().into_owned(),
                ink,
            ))
            .child(body)
    }

    /// The step's picture, `size` large.
    fn picture(
        &mut self,
        size: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.step == Step::Know {
            if self.player.is_none()
                && let Some(clip) = crate::whats_new::tour_clip(TOPICS[self.topic].clip)
            {
                let clip = clip.of(self.dark);
                self.player = Some(cx.new(|cx| Player::new("welcome-stage", clip, window, cx)));
            }
            let Some(player) = &self.player else {
                return div().w(size.width).h(size.height).into_any_element();
            };
            player.update(cx, |player, _| player.set_size(size));
            return player.clone().into_any_element();
        }
        let default;
        let s = if let Some(s) = current(cx) {
            s
        } else {
            default = Settings::default();
            &default
        };
        let shape = self.shape(s);
        let picture = if self.step == Step::Connect {
            preview::opens_in(self.connect_now(s).takeover, shape, &self.sample, size)
        } else {
            preview::arke(shape, &self.sample, size)
        }
        .debug_selector(|| "welcome-stage".to_owned());
        // The first one comes with the page.
        if self.turn == 0 || !crate::motion::enabled() {
            return picture.into_any_element();
        }
        picture
            .with_animation(
                ("welcome-picture", self.turn),
                crate::motion::enter(),
                // Not from nothing: most of it stays the same from one choice to the next.
                |el, t| crate::motion::fade_in(el, 0.75f32.mul_add(t, 0.25)),
            )
            .into_any_element()
    }

    /// The row at the bottom: the steps by name, then the ways on.
    fn foot(&self, ink: &OverLights, cx: &mut Context<Self>) -> Div {
        let last = self.step == Step::Know;
        let names = Step::ALL.into_iter().enumerate().map(|(ix, step)| {
            full_page::foot_name(
                ("welcome-name", ix),
                step.name().into_owned(),
                step == self.step,
                ink,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.go(step, cx)))
        });
        // In a narrow page the names have no room; the buttons go through the steps.
        let names = if self.layout.narrow() {
            div().flex_1().into_any_element()
        } else {
            let label = t!("onboarding.welcome").into_owned();
            full_page::foot_names("welcome-names", label, names).into_any_element()
        };
        let back = last || (self.layout.narrow() && self.step != Step::Habits);
        // One control to the end: the keyboard stays on it when its name changes.
        let on = if last {
            Button::new("welcome-next", t!("welcome.start").into_owned())
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        } else {
            Button::new("welcome-next", t!("welcome.next").into_owned())
                .on_click(cx.listener(|this, _, window, cx| this.turn_page(true, window, cx)))
        };
        self.layout
            .foot(ink)
            .child(names)
            .when(!last, |d| {
                d.child(
                    full_page::quiet("welcome-skip", t!("welcome.skip").into_owned(), ink)
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                )
            })
            .when(back, |d| {
                d.child(
                    full_page::outlined("welcome-back", t!("welcome.back").into_owned(), ink)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.turn_page(false, window, cx)),
                        ),
                )
            })
            .child(
                on.variant(ButtonVariant::Primary)
                    .size(ButtonSize::Regular)
                    .track_focus(&self.next)
                    .key_stop(),
            )
    }
}

impl gpui::Render for WelcomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if theme::is_dark() != self.dark {
            self.dark = theme::is_dark();
            self.lights.settle();
            self.show_clip(cx);
        }
        let ink = theme::over_lights();
        // A name in the bottom row goes with the row's names, and Back with it.
        if self.layout.begin(window) && self.has_keys(window, cx) {
            window.focus(&self.next, cx);
        }
        let measure = self.layout.measure(|this: &mut Self| &mut this.layout, cx);
        let stage = self.layout.stage(window);
        let picture = self.picture(stage, window, cx);
        let words = self.words(&ink, window, cx);
        let middle = self
            .layout
            .middle("welcome-middle", words, (picture, stage));
        let title = self.step.title();
        let stop = if title.ends_with(['?', '？']) {
            ""
        } else {
            "."
        };
        let said = format!("{title}{stop} {}", self.step.lead());
        let turned = |forward| {
            cx.listener(move |this: &mut Self, _: &gpui::MouseUpEvent, window, cx| {
                this.turn_page(forward, window, cx);
                cx.stop_propagation();
            })
        };
        let (back, on) = (turned(false), turned(true));
        div()
            .id("welcome")
            .key_context("WelcomePage")
            .relative()
            .size_full()
            .overflow_hidden()
            .on_key_down(cx.listener(|_, e, window, cx| Self::on_key(e, window, cx)))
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
                            .id("welcome-page")
                            .debug_selector(|| "welcome-page".to_owned())
                            .track_focus(&self.focus)
                            .a11y(gpui::Role::Group, t!("onboarding.welcome").into_owned())
                            .a11y_announce(move || Some(said))
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(middle)
                            .child(self.foot(&ink, cx)),
                    ),
                "welcome-appear",
                0.,
                0.,
            ))
    }
}

// --- Parts ---

fn takeover_words(takeover: Takeover) -> (Cow<'static, str>, Cow<'static, str>) {
    match takeover {
        Takeover::Off => (t!(KEEP_TITLE), t!("onboarding.takeover_off_desc")),
        Takeover::Folders => (
            t!("settings.takeover"),
            t!("onboarding.takeover_folders_desc"),
        ),
        Takeover::FoldersAndWinE => (t!("onboarding.takeover_all"), t!("settings.win_e_desc")),
    }
}

fn theme_name((mode, shade): (ThemeMode, Option<DarkShade>)) -> Cow<'static, str> {
    match (mode, shade) {
        (ThemeMode::System, _) => t!("settings.theme_system"),
        (ThemeMode::Light, _) => t!("settings.theme_light"),
        (ThemeMode::Dark, Some(DarkShade::Gray)) => t!("settings.theme_gray"),
        (ThemeMode::Dark, Some(DarkShade::Pure)) => t!("settings.theme_pure_black"),
        (ThemeMode::Dark, _) => t!("settings.theme_dark"),
    }
}

/// A group of choices under each other.
fn column(group: Stateful<Div>) -> AnyElement {
    group
        .flex_col()
        .flex_nowrap()
        .gap(theme::s_2())
        .into_any_element()
}

/// A row of choices under its name.
fn labelled(label: Cow<'static, str>, choices: AnyElement, ink: &OverLights) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .child(
            div()
                .text_size(theme::fs_13())
                .font_weight(theme::FW_STRONG)
                .text_color(ink.text)
                .child(label.into_owned()),
        )
        .child(choices)
}

/// A choice's name and the line under it.
fn words(name: String, line: Option<String>, color: gpui::Rgba, ink: &OverLights) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .font_weight(theme::FW_STRONG)
                .text_color(color)
                .child(name),
        )
        .children(line.map(|line| {
            div()
                .text_size(theme::fs_13())
                .text_color(ink.soft)
                .child(line)
        }))
}

/// One of a column of choices: a radio button, its name and what it does.
fn option_row(
    (id, ix): (&'static str, usize),
    (name, desc): (Cow<'static, str>, Cow<'static, str>),
    on: bool,
    (focused, keys): panel::Held,
    on_pick: OnPick,
    ink: &OverLights,
) -> AnyElement {
    let label = name.to_string();
    // The line under the name is read as its description: inside the row it is no node of its own.
    let spoken = crate::a11y::active().then(|| desc.to_string());
    let dot = div()
        .flex_none()
        // Level with the middle of the name beside it, as tall as its line.
        .mt(theme::s_2())
        .size(theme::width_for_text(18.))
        .rounded(theme::R_FULL)
        .flex()
        .items_center()
        .justify_center()
        .map(|d| {
            if on {
                d.bg(theme::signal()).child(
                    div()
                        .size(theme::width_for_text(7.))
                        .rounded(theme::R_FULL)
                        .bg(theme::on_signal()),
                )
            } else {
                d.border_1().border_color(ink.soft)
            }
        });
    full_page::choice((id, ix), on, ink)
        .debug_selector(move || format!("{id}-{ix}"))
        .a11y_lazy(gpui::Role::RadioButton, move || label)
        .when_some(spoken, |d, spoken| {
            d.a11y_node(move |node| node.set_description(spoken))
        })
        .aria_toggled(crate::a11y::toggled(on))
        .when(
            focused && on,
            gpui::StatefulInteractiveElement::aria_active_descendant,
        )
        .when(keys && on, |d| d.shadow(theme::focus_ring()))
        .w_full()
        .child(dot)
        .child(words(
            name.into_owned(),
            Some(desc.into_owned()),
            ink.text,
            ink,
        ))
        .on_click(move |_, _, cx| on_pick(cx))
        .into_any_element()
}

/// A box to tick, with a line under its name that a screen reader reads after it.
fn check_row(
    id: &'static str,
    name: Cow<'static, str>,
    line: Option<Cow<'static, str>>,
    on: bool,
    ink: &OverLights,
    toggle: impl Fn(&mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            Checkbox::new(id, name.into_owned(), on)
                .key_stop()
                .gap(theme::s_12())
                .font_weight(theme::FW_STRONG)
                .text_color(ink.text)
                .on_toggle(move |_, _, cx| toggle(cx)),
        )
        .children(line.map(|line| {
            let line = line.into_owned();
            let spoken = line.clone();
            div()
                .id(gpui::SharedString::from(format!("{id}-line")))
                .a11y_text(move || spoken)
                .pl(theme::icon() + theme::s_12())
                .text_size(theme::fs_13())
                .text_color(ink.soft)
                .child(line)
        }))
}

/// A theme as a small window, whatever the one in use; the system's is half light, half dark.
fn theme_picture((mode, shade): (ThemeMode, Option<DarkShade>), dark: DarkShade) -> Div {
    let height = theme::scaled_px(40.);
    let half = |dark: Option<DarkShade>| {
        let look = TileLook::mode(dark);
        let bar = move || {
            div()
                .h(px(3.))
                .w_full()
                .rounded(theme::R_FULL)
                .bg(look.faint)
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .bg(look.paper)
            .child(
                div()
                    .w(gpui::relative(0.3))
                    .h_full()
                    .flex_none()
                    .bg(look.frame),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(theme::s_4())
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(5.))
                    .child(bar())
                    .child(bar())
                    .child(bar()),
            )
    };
    let picture = div()
        .w_full()
        .h(height)
        .flex()
        .overflow_hidden()
        .rounded(theme::r_4())
        .shadow(theme::elev_1());
    match mode {
        ThemeMode::System => picture.child(half(None)).child(half(Some(dark))),
        ThemeMode::Light => picture.child(half(None)),
        ThemeMode::Dark => picture.child(half(shade)),
    }
}

/// A few files as Arke's own icons or the system's show them, whichever are in use.
fn icon_samples(icons: FileIcons) -> AnyElement {
    let size = theme::scaled_px(20.);
    // Two: with a third the name beside them is cut in a page of the usual width.
    let samples = [(FileKind::Folder, ""), (FileKind::Pdf, "pdf")];
    div()
        .flex()
        .flex_none()
        .gap(theme::s_4())
        .children(samples.map(|(kind, ext)| match icons {
            FileIcons::Arke => crate::explorer::arke_icon(kind, ext, size),
            FileIcons::System => crate::explorer::system_icon(kind, ext, size),
        }))
        .into_any_element()
}
