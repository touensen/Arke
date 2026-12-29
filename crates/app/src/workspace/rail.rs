// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The collapsed sidebar (#91, #122): a narrow column of icons, toggled with Ctrl+B or the button at
//! its top. Home, the quick access folders, the pinned folders, the Recycle Bin and the Shelf, the
//! drives (as their letters), the network places (with the start of their names), the vertical tabs
//! and Settings stay one click away, with their names on hover.
//!
//! Resting the pointer on the column opens the full sidebar over the content until the pointer
//! leaves it, like a browser's collapsed vertical tabs, when that is on (right click the column, or
//! Settings). For who opens it by accident on the way to a button, Settings can keep it to the
//! window's left edge, beside the buttons (#1154, `Settings::peek_at`). Clicking the Shelf opens it
//! the same way, since its items need the full width.
//!
//! A window too narrow for the full sidebar shows the column whatever the setting says (#480), and
//! Ctrl+B and the button open the sidebar over the content there, with the keyboard in it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, DispatchPhase, ElementId, MouseButton, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, Window, canvas, deferred, div, prelude::*, px, svg,
};

use super::sidebar::{Shape, Sidebar, SidebarAction, TABS_GIVE_WAY, favorite_label, place_icon};
use super::{OpenPalette, ToggleSidebar, TooltipBelowExt as _, Workspace};
use crate::layout::marks::{self, Mark};

/// The full sidebar opened over the collapsed one: whether it is open, the hover changes that
/// open and close it after a rest, and the copy fading out once it closed. Only this module reads
/// or changes it; the rest of the window asks [`Peek::is_open`].
#[derive(Default)]
pub(super) struct Peek {
    /// The collapsed sidebar is open over the content (pointer resting on it, or the Shelf
    /// clicked in it).
    open: bool,
    /// Bumped by every hover change, so a pending open or close that is no longer wanted drops.
    hover: u64,
    /// A close is pending (the pointer left the open sidebar).
    closing: bool,
    /// Opened for a favorite's rename box from the keyboard (Home's menu): the pointer doesn't
    /// close it, the rename's end does (#795).
    held: Held,
    /// The open-over-the-content sidebar just closed and fades out (serial, for the animation id).
    ghost: Option<u64>,
    ghost_task: Option<gpui::Task<()>>,
    /// The column was there for want of room at the last render, not by the setting (#480).
    squeezed: bool,
}

/// What holds the full sidebar open over the collapsed one, whatever the pointer does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Held {
    #[default]
    No,
    /// A favorite's rename box, until the rename ends (#795).
    ForRename,
    /// The keyboard, until it leaves the sidebar ("Show shelf", #2203).
    ForKeys,
}

impl Peek {
    /// The full sidebar is open over the collapsed one.
    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    /// Open for the keyboard, until it leaves the sidebar.
    pub(super) const fn held_for_keys(&self) -> bool {
        matches!(self.held, Held::ForKeys)
    }

    /// Something holds it open whatever the pointer does.
    const fn is_held(&self) -> bool {
        !matches!(self.held, Held::No)
    }

    /// The full sidebar is over the column, open or fading out.
    pub(super) const fn covers(&self) -> bool {
        self.open || self.ghost.is_some()
    }

    /// A hover change: a pending open or close from before it drops. Returns the change's
    /// ticket, which a pending open or close checks with [`Self::is_current`].
    const fn bump(&mut self) -> u64 {
        self.hover += 1;
        self.hover
    }

    /// Opens at once, whatever the pointer was about to do.
    pub(super) const fn open_now(&mut self) {
        self.bump();
        self.open = true;
    }

    /// No hover change came after the one that gave `ticket`.
    const fn is_current(&self, ticket: u64) -> bool {
        self.hover == ticket
    }
}

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::Role;
use crate::explorer::enter::into_zip;
use crate::explorer::{DropPlace, Explorer, TakesDrops, file_icon, path_icon};
use crate::settings::{PeekAt, SettingsStore, SidebarSection};
use crate::shell::PlaceKind;
use crate::theme;

/// Side of a rail button.
pub(super) const BUTTON: f32 = 36.;

/// Height of `n` buttons stacked with their gaps.
fn buttons_h(n: f32) -> gpui::Pixels {
    px(BUTTON) * n + theme::s_2() * (n - 1.).max(0.)
}

/// A list of buttons in the column, one above the other.
fn stacked(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .items_center()
        .gap(theme::s_2())
}

/// What such a list scrolls in, `keep` buttons high at least. The list that gives way last has a
/// shrink factor of 1 and the others more: once only factors below 1 are left, a column takes up
/// no more than that share of what it lacks.
fn list_frame(keep: f32) -> gpui::Div {
    div().w_full().flex_initial().min_h(buttons_h(keep))
}

/// How high what doesn't scroll in the column is: the `toggle`'s row, `buttons` and `rules`, the
/// gaps between it all and the lists, and the space above the bottom.
fn fixed_h(toggle: bool, buttons: usize, rules: usize) -> gpui::Pixels {
    let gap = theme::s_2();
    let rule = px(1.) + theme::s_4() * 2.;
    let toggle = if toggle { theme::h_bar() } else { px(0.) };
    toggle
        + (px(BUTTON) + gap) * buttons as f32
        + (rule + gap) * rules as f32
        + gap * 5.
        + theme::s_8()
        + theme::paper_gap()
}

/// How many buttons each list that scrolls keeps in view however short the window gets: the
/// places above the tabs, those below, the workspaces and the tabs, `lens` long. Two, while the
/// column has `room` for them; in the smallest window that would push the buttons at the bottom
/// out of it, so they go down to one, and the places, which Ctrl+B also shows, to none (#480).
fn kept_in_view(room: gpui::Pixels, lens: [usize; 4]) -> [f32; 4] {
    let mut kept = lens.map(|len| len.min(2));
    let steps = [(0, 1), (1, 1), (2, 1), (3, 1), (0, 0), (1, 0)];
    for (list, least) in steps {
        let taken = kept
            .iter()
            .fold(px(0.), |sum, n| sum + buttons_h(*n as f32));
        if taken <= room {
            break;
        }
        kept[list] = kept[list].min(least);
    }
    kept.map(|n| n as f32)
}
/// How long the pointer must rest, still, on the column before the full sidebar opens over the
/// content. Moving restarts it and a click cancels it: someone heading for a drive or a tab gets
/// there and clicks without the sidebar opening under the pointer. A quarter of a second: half a
/// second felt like waiting for it (#511, #520).
pub(super) const PEEK_OPEN: Duration = Duration::from_millis(250);
/// The strip along the window's left edge where resting opens the sidebar when only the edge
/// should (#1154, `PeekAt::Edge`), at 100%: narrower than the margin left of the column's buttons (8 px), so it never takes a pointer
/// heading for one of them. Maximized, the screen's edge stops the pointer in it.
const PEEK_EDGE: f32 = 6.;
/// How long the pointer can be outside the open sidebar before it closes (a slip past its edge
/// doesn't close it).
pub(super) const PEEK_CLOSE: Duration = Duration::from_millis(200);

/// One square button of the rail: an icon, its name on hover.
fn rail_button(
    id: impl Into<ElementId>,
    icon: AnyElement,
    label: &str,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector({
            let label = label.to_owned();
            move || format!("rail {label}")
        })
        .a11y_button(label.to_owned())
        .aria_selected(selected)
        .relative()
        .w(px(BUTTON))
        // Taller for an icon with letters under it, in a larger interface or with larger text.
        .min_h(px(BUTTON))
        .py(theme::s_2())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .when(selected, |d| d.bg(theme::selection()))
        .when(!selected, |d| d.hover(|s| s.bg(theme::wash())))
        .child(icon)
        .tooltip(crate::workspace::tooltip(label.to_owned()))
}

fn icon(icon: Icon, selected: bool) -> AnyElement {
    svg()
        .path(icon.path())
        .size(theme::icon())
        .flex_none()
        .text_color(if selected {
            theme::text()
        } else {
            theme::text_muted()
        })
        .into_any_element()
}

/// A thin line between groups of buttons.
fn divider() -> AnyElement {
    div()
        .flex_none()
        .w(crate::theme::scaled_px(24.))
        .h(px(1.))
        .my(theme::s_4())
        .bg(theme::line())
        .into_any_element()
}

impl Workspace {
    /// Ctrl+B or the sidebar button: the setting is kept, so the next window starts the same way.
    pub(super) fn toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_is_rail() && theme::sidebar_squeezed() {
            self.toggle_squeezed(window, cx);
            return;
        }
        let collapsing = !theme::sidebar_collapsed();
        self.collapse_sidebar(collapsing, true, window, cx);
    }

    /// Whether this window's sidebar is its column of icons: the setting, or no room for all of
    /// it. The theme's answer is that of the window drawn last, so an event asks here first.
    pub(crate) fn sidebar_is_rail(&self) -> bool {
        theme::set_sidebar_squeezed(theme::squeezes_sidebar(self.last_viewport_width));
        theme::sidebar_collapsed()
    }

    /// The sidebar turns to its column of icons in a window too narrow for it, and back once
    /// there is room. Whether the keyboard was in it, and has to go to the folder.
    pub(super) fn squeeze_sidebar(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        self.last_viewport_width = window.viewport_size().width;
        self.sidebar_is_rail();
        let squeezed = theme::sidebar_squeezed();
        if self.sidebar.read(cx).peek.squeezed == squeezed {
            return false;
        }
        // The keyboard in the sidebar would go with it, as when it collapses.
        let had_keys = squeezed && self.sidebar.read(cx).focus.contains_focused(window, cx);
        self.sidebar.update(cx, |s, cx| {
            s.peek.bump();
            s.peek.squeezed = squeezed;
            s.peek.open = false;
            s.peek.held = Held::No;
            cx.notify();
        });
        for spot in self.drawn().spots() {
            self.view_at(spot).update(cx, |_, cx| cx.notify());
        }
        had_keys
    }

    /// Ctrl+B or the sidebar button where the window has no room for the full sidebar: it opens
    /// over the content, with the keyboard in it until that leaves, or closes again.
    fn toggle_squeezed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar.read(cx).peek.open {
            self.hold_peek(Held::ForKeys, cx);
            self.focus_region(super::sidebar_keys::Region::Sidebar, window, cx);
            return;
        }
        let had_keys = self.sidebar.read(cx).focus.contains_focused(window, cx);
        self.sidebar.update(cx, |s, _| {
            s.peek.bump();
            s.peek.open = false;
            s.peek.held = Held::No;
        });
        self.fade_out_peek(cx);
        cx.notify();
        if had_keys {
            self.focus_active(window, cx);
        }
    }

    /// Collapses the sidebar to its column of icons or expands it (`collapse`), keeping the
    /// setting. `slide`: expanding, the full sidebar slides out of the column, as for Ctrl+B; a
    /// drag of its edge (#772) has it follow the pointer instead.
    pub(super) fn collapse_sidebar(
        &mut self,
        collapse: bool,
        slide: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let peeking = self.sidebar.update(cx, |s, _| {
            s.peek.held = Held::No;
            std::mem::take(&mut s.peek.open)
        });
        // The keyboard in the sidebar would go with it: it moves to the folder (#795).
        let had_keys = collapse && self.sidebar.read(cx).focus.contains_focused(window, cx);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.sidebar_collapsed = collapse, cx);
        });
        if slide {
            self.slide_sidebar(collapse, peeking, cx);
        } else {
            // Now rather than when the settings are next applied: a drag's next move reads it.
            theme::set_sidebar_collapsed(collapse);
            cx.notify();
        }
        if had_keys {
            self.focus_active(window, cx);
        }
    }

    /// Opens the full sidebar over the collapsed one for a favorite's rename box, which is drawn
    /// there: Rename in Home's menu works with the sidebar collapsed too (#795). It stays open
    /// until [`Self::end_rename_peek`].
    pub(super) fn rename_peek(&mut self, cx: &mut Context<Self>) {
        self.hold_peek(Held::ForRename, cx);
    }

    /// Opens the full sidebar over the collapsed one, held open (`held`) until
    /// [`Self::end_rename_peek`].
    pub(super) fn hold_peek(&self, held: Held, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, _| {
            s.peek.bump();
            s.peek.open = true;
            s.peek.held = held;
        });
        cx.notify();
    }

    /// The rename ended: the full sidebar opened for it goes back into the column.
    pub(super) fn end_rename_peek(&mut self, cx: &mut Context<Self>) {
        let held = self
            .sidebar
            .update(cx, |s, _| std::mem::take(&mut s.peek.held));
        if held != Held::No && self.sidebar.read(cx).peek.open {
            self.sidebar.update(cx, |s, _| {
                s.peek.bump();
                s.peek.open = false;
            });
            self.fade_out_peek(cx);
            cx.notify();
        }
    }

    /// The column takes its new width at once, so the panes beside it are laid out once, in their
    /// final size, and nothing waits on the motion. Collapsing, the full sidebar goes at once, as
    /// a command closes what it chose to: sliding its rows over the column of icons and the
    /// content as it faded left an afterimage of them there (#1046). Only the one open over the
    /// content fades away (`fade_out_peek`), as a dismissed surface does. Expanding, it slides
    /// out from the column (`motion::ease_out_soft` over `motion::BASE`, styled in place, so it
    /// takes clicks throughout); the sidebar that was already open over the content stays where
    /// it is. Instant with Windows animations off.
    fn slide_sidebar(&mut self, collapsing: bool, peeking: bool, cx: &mut Context<Self>) {
        if !collapsing && !peeking {
            self.sidebar.update(cx, |s, _| s.expand_cue.fire());
        }
        cx.notify();
    }

    /// How far the full sidebar travels sliding into or out of the column of icons: from its own
    /// right edge to the column's.
    pub(super) fn drawer_travel() -> f32 {
        f32::from(theme::sidebar_full_width() - theme::rail_w())
    }

    /// The button that collapses or expands the sidebar of window `ws`.
    pub(super) fn sidebar_toggle(
        ws: gpui::WeakEntity<Self>,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let label = if theme::sidebar_collapsed() {
            t!("sidebar.expand")
        } else {
            t!("sidebar.collapse")
        }
        .into_owned();
        div()
            .id("sidebar-toggle")
            .debug_selector(|| "sidebar-toggle".to_owned())
            .a11y_button(label.clone())
            .when_some(crate::commands::key_now("toggle_sidebar", cx), |d, key| {
                d.aria_keyshortcuts(key)
            })
            .size(theme::h_ctl())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash_strong()))
            .child(icon(Icon::Sidebar, false))
            // Below the button like Back and Forward beside it, not at the mouse (#246).
            .tooltip_below(crate::commands::with_key(&label, "toggle_sidebar", cx))
            // Where the layout editor finds it (`layout/marks.rs`).
            .map(|d| marks::mark(d, Mark::Item(crate::layout::Item::SidebarToggle)))
            // Hide it (#948), Ctrl+B staying; the navigation group's "Show hidden items" and the
            // layout editor bring it back.
            .on_mouse_down(MouseButton::Right, {
                let ws = ws.clone();
                move |e: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    let _ = ws.update(cx, |this, cx| {
                        let mut items =
                            super::arrange::item_rows(crate::layout::Item::SidebarToggle, &[]);
                        items.extend(super::arrange::area_rows(crate::layout::Area::Nav, cx));
                        items.push(super::arrange::edit_row());
                        this.open_sidebar_menu(e.position, items, cx);
                    });
                }
            })
            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = ws.update(cx, |this, cx| {
                    this.toggle_sidebar(&ToggleSidebar, window, cx);
                });
            })
    }

    /// Whether the sidebar's button was hidden (#948): it isn't drawn then, but while the layout
    /// editor is open, faded, so it can be shown again.
    pub(super) fn sidebar_toggle_hidden(cx: &App) -> bool {
        SettingsStore::try_global(cx).is_some_and(|s| {
            crate::layout::is_hidden(crate::layout::Item::SidebarToggle, &s.read(cx).settings)
        })
    }

    /// The pointer moved over the column, to `x` in the window, or left it (`None`): open the full
    /// sidebar over the content once it has rested there, still, for a moment, where the settings
    /// say it does. Moving again, clicking or leaving before then cancels it.
    fn rail_hovered(&mut self, x: Option<gpui::Pixels>, cx: &mut Context<Self>) {
        let ticket = self.sidebar.update(cx, |s, _| s.peek.bump());
        let opens = match SettingsStore::global(cx).read(cx).settings.peek_at() {
            PeekAt::Off => false,
            PeekAt::Column => x.is_some(),
            PeekAt::Edge => x.is_some_and(|x| x < theme::scaled_px(PEEK_EDGE)),
        };
        if !opens || self.sidebar.read(cx).peek.open {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PEEK_OPEN).await;
            let _ = this.update(cx, |this, cx| {
                if this.sidebar.read(cx).peek.is_current(ticket) && this.sidebar_is_rail() {
                    this.sidebar.update(cx, |s, _| s.peek.open = true);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pointer moved anywhere in the window: past the open sidebar's edge it closes after a
    /// moment; back over it, it stays.
    pub(super) fn peek_pointer_moved(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let peek = &self.sidebar.read(cx).peek;
        if !peek.open || peek.is_held() {
            return;
        }
        // A favorite being dragged out of it to be removed: it stays until the drag ends.
        let outside = e.position.x > theme::sidebar_full_width()
            && !self.sidebar.read(cx).favorite_drag.pin_dragging;
        if !outside {
            // Cancels a pending close.
            self.sidebar.update(cx, |s, _| s.peek.bump());
            return;
        }
        self.close_peek_soon(cx);
    }

    /// The pointer left the window (past the open sidebar's edge or not: a pointer that went out
    /// to the left never moves over the content): the open sidebar closes after the same moment
    /// (#841). The one held open for a rename stays until the rename ends.
    pub(super) fn peek_pointer_left(&mut self, cx: &mut Context<Self>) {
        let sidebar = self.sidebar.read(cx);
        if !sidebar.peek.open || sidebar.peek.is_held() || sidebar.favorite_drag.pin_dragging {
            return;
        }
        self.close_peek_soon(cx);
    }

    /// Close the open sidebar after [`PEEK_CLOSE`], unless a hover change comes first.
    fn close_peek_soon(&mut self, cx: &mut Context<Self>) {
        if self.sidebar.read(cx).peek.closing {
            return;
        }
        self.sidebar.update(cx, |s, _| s.peek.closing = true);
        let ticket = self.sidebar.update(cx, |s, _| s.peek.bump());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PEEK_CLOSE).await;
            let _ = this.update(cx, |this, cx| {
                this.sidebar.update(cx, |s, _| s.peek.closing = false);
                if this.sidebar.read(cx).peek.is_current(ticket) {
                    this.sidebar.update(cx, |s, _| s.peek.open = false);
                    this.fade_out_peek(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Window-wide listener for the pointer leaving the window (Windows sends no more moves
    /// then), for [`Self::peek_pointer_left`].
    pub(super) fn watch_pointer_exit(cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = this.update(cx, Self::peek_pointer_left);
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// The full sidebar went away (the pointer left the one open over the content, or Ctrl+B
    /// collapsed it): draw it sliding back into the column of icons as it fades, for
    /// `motion::EXIT`.
    fn fade_out_peek(&mut self, cx: &mut Context<Self>) {
        if !crate::motion::enabled() {
            return;
        }
        let serial = self.sidebar.read(cx).peek.ghost.unwrap_or(0) + 1;
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(crate::motion::EXIT + Duration::from_millis(20))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sidebar.read(cx).peek.ghost == Some(serial) {
                    this.sidebar.update(cx, |s, _| s.peek.ghost = None);
                    cx.notify();
                }
            });
        });
        self.sidebar.update(cx, |s, _| {
            s.peek.ghost = Some(serial);
            s.peek.ghost_task = Some(task);
        });
    }

    /// Right click on the column: turn opening on hover on or off.
    pub(super) fn set_sidebar_peek(on: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.sidebar_peek = on, cx));
    }
}

/// The column of icons, the full sidebar opened over it, and the title row of the full sidebar:
/// drawn by the sidebar, what they do to the window going through [`Sidebar::on_window`].
impl Sidebar {
    /// The navigation group's buttons put in the sidebar's top row (#707), in their order, each
    /// with whether it is hidden: the hidden ones only while the layout editor is open (`editing`),
    /// drawn faded. Whatever is in the panes' bars leaves the row the mark, the drag area and the
    /// sidebar's button.
    fn brand_row_items(editing: bool, cx: &App) -> Vec<(crate::layout::Item, bool)> {
        let here: Vec<(crate::layout::Item, bool)> = SettingsStore::try_global(cx).map_or_else(
            || {
                crate::layout::Region::Nav
                    .items()
                    .iter()
                    .map(|i| (*i, false))
                    .collect()
            },
            |s| {
                let s = &s.read(cx).settings;
                crate::layout::nav_order(crate::settings::NavPlace::SidebarTop, s)
                    .into_iter()
                    .map(|i| (i, crate::layout::is_hidden(i, s)))
                    .filter(|(_, hidden)| editing || !hidden)
                    .collect()
            },
        );
        if editing { here } else { Self::fitting(here) }
    }

    /// Vertical tabs: the sidebar top row has the Arke mark, then back, forward and refresh for the
    /// active pane (like Arc); the rest is window drag area. The mark sits on the sidebar's icon
    /// column; no name, since the taskbar and Alt+Tab already show it.
    pub(super) fn render_brand_row(&self, cx: &App) -> Option<gpui::Div> {
        use crate::explorer::{GoForward, Refresh, ghost_button, ghost_button_signal};
        let view = self.props.view.clone()?;
        let (can_back, can_forward, can_refresh) = view.read(cx).nav_state();
        // With animations off, a refresh that just landed tints the button instead (#612).
        let refreshed = view.read(cx).refresh_tinted();
        let nav = move |run: fn(&mut Explorer, &mut Window, &mut Context<Explorer>)| {
            let view = view.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |e, cx| run(e, window, cx));
            }
        };
        let props = &self.props;
        let (back_tip, forward_tip) = props.nav_tips.clone();
        let editing = marks::on();
        let here = Self::brand_row_items(editing, cx);
        // Where the layout editor finds the group's buttons and the row (`layout/marks.rs`).
        let mark = |item| marks::mark(div(), Mark::Item(item));
        let mut buttons: Vec<AnyElement> = Vec::new();
        for (item, hidden) in here {
            use crate::layout::Item;
            let el = match item {
                Item::Back => self.brand_back(can_back, back_tip.clone(), cx),
                Item::Forward => mark(Item::Forward)
                    .on_mouse_down(MouseButton::Right, self.history_menu(false))
                    .child(ghost_button(
                        "forward",
                        Icon::ArrowRight,
                        can_forward,
                        forward_tip.clone(),
                        nav(|e, w, cx| e.go_forward(&GoForward, w, cx)),
                    ))
                    .into_any_element(),
                Item::Refresh => mark(Item::Refresh)
                    .on_mouse_down(MouseButton::Right, self.nav_item_menu(Item::Refresh))
                    .child(ghost_button_signal(
                        "refresh",
                        Icon::Refresh,
                        refreshed,
                        can_refresh,
                        crate::commands::with_key(t!("nav.refresh"), "refresh", cx),
                        nav(|e, w, cx| e.refresh(&Refresh, w, cx)),
                    ))
                    .into_any_element(),
                _ => mark(Item::EditLayout)
                    .on_mouse_down(MouseButton::Right, self.nav_item_menu(Item::EditLayout))
                    .child(crate::explorer::edit_layout_button())
                    .into_any_element(),
            };
            buttons.push(if hidden {
                div().opacity(0.35).child(el).into_any_element()
            } else {
                el
            });
        }
        // The sidebar's button, unless it was hidden (#948); faded while the layout editor is
        // open, as the hidden buttons beside it are.
        let toggle_hidden = Workspace::sidebar_toggle_hidden(cx);
        let toggle = (editing || !toggle_hidden).then(|| {
            let toggle = Workspace::sidebar_toggle(self.workspace.clone(), cx);
            div()
                .pr(theme::s_8())
                .when(toggle_hidden, |d| d.opacity(0.35))
                .child(toggle)
        });
        // Nothing left in the row but the mark (every button hidden or in the panes' bars): it
        // isn't drawn, so no empty strip stays above the sections (#937). The window is still
        // moved by the panes' bars.
        if buttons.is_empty() && toggle.is_none() {
            return None;
        }
        Some(
            marks::mark(div(), Mark::SidebarTop)
                .w(theme::sidebar_full_width())
                .h(theme::h_bar())
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::s_2())
                // The mark and the space around it drag the window too, as File Explorer's top
                // left does: a window pushed mostly off the right edge shows only this part
                // (#1116). Same left edge as the sidebar items below.
                .child(
                    super::drag_area_of("brand-mark", self.workspace.clone())
                        .h_full()
                        .flex()
                        .items_center()
                        .pl(theme::s_12())
                        .child(crate::brand::sidebar_mark()),
                )
                .children(buttons)
                .child(
                    super::drag_area_of("brand", self.workspace.clone())
                        .h_full()
                        .flex_1()
                        .min_w_0(),
                )
                .children(toggle),
        )
    }

    /// The buttons of the sidebar's top row a narrow sidebar has room for, beside the mark and the
    /// sidebar's own button, which they pushed out over the tabs (#985). The layout editor's goes
    /// first (it is in the menus too), then Refresh (F5), then Forward.
    fn fitting(mut here: Vec<(crate::layout::Item, bool)>) -> Vec<(crate::layout::Item, bool)> {
        use crate::layout::Item;
        let mark = theme::s_4() + theme::icon() + theme::s_8() + theme::s_2();
        let toggle = theme::s_2() + theme::h_ctl() + theme::s_8();
        let room = theme::sidebar_full_width() - theme::s_12() - mark - toggle;
        let button = theme::h_ctl() + theme::s_2();
        for item in [Item::EditLayout, Item::Refresh, Item::Forward] {
            if button * here.len() as f32 <= room {
                break;
            }
            here.retain(|(i, _)| *i != item);
        }
        here
    }

    /// Back in the sidebar's top row: with Settings or a page with nothing before it open, it
    /// closes the page; otherwise it goes back in the active pane's history, its right click
    /// listing it.
    fn brand_back(&self, can_back: bool, tip: impl std::fmt::Display, cx: &App) -> AnyElement {
        use crate::explorer::{GoBack, ghost_button};
        let props = &self.props;
        let Some(view) = props.view.clone() else {
            return div().into_any_element();
        };
        if props.settings_open
            || props.whats_new_open
            || props.welcome_open
            || ((props.recycle_open || props.home_open) && !can_back)
        {
            // With Settings open, or a page with nothing before it, back closes
            // the page and shows the folder under it. Home and the Recycle Bin
            // with a history before them step through it like any other
            // location.
            let close = ghost_button(
                "back",
                Icon::ArrowLeft,
                true,
                crate::commands::with_key(t!("nav.back"), "go_back", cx),
                self.on_window(|this, _: &ClickEvent, window, cx| {
                    // The welcome page alone: the tab it was opened from
                    // (What's new, Settings) comes back and stays.
                    if this.welcome_open() {
                        this.close_welcome(window, cx);
                        return;
                    }
                    this.close_settings(&super::settings_panel::CloseSettings, window, cx);
                    this.close_recycle(window, cx);
                    this.close_home(window, cx);
                    this.close_whats_new(window, cx);
                }),
            );
            // The layout editor arranges it here too: over Home it found no Back (#1690).
            marks::mark(div(), Mark::Item(crate::layout::Item::Back))
                .child(close)
                .into_any_element()
        } else {
            // Hovering here during a drag goes back after a countdown, an escape hatch for a
            // wrong spring-open.
            marks::mark(div(), Mark::Item(crate::layout::Item::Back))
                .on_mouse_down(MouseButton::Right, self.history_menu(true))
                .child(crate::spring::back_target(
                    "sidebar",
                    crate::spring::Target::Workspace(self.workspace.clone()),
                    can_back,
                    ghost_button(
                        "back",
                        Icon::ArrowLeft,
                        can_back,
                        tip,
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            view.update(cx, |e, cx| e.go_back(&GoBack, window, cx));
                        },
                    ),
                    cx,
                ))
                .into_any_element()
        }
    }

    /// Right click on Refresh or the pen in the sidebar's top row: where else the navigation group
    /// can go, and hiding the button (R-6).
    fn nav_item_menu(
        &self,
        item: crate::layout::Item,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        self.on_window(move |this, e: &MouseDownEvent, _, cx| {
            let items = super::arrange::nav_item_menu(item, cx);
            this.open_sidebar_menu(e.position, items, cx);
        })
    }

    /// Right click on a back or forward button outside the panes: lists the active pane's
    /// folders.
    fn history_menu(
        &self,
        back: bool,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        self.on_window(move |this, e: &MouseDownEvent, _, cx| {
            let view = this.active_view().clone();
            this.open_history_menu(&view, back, e.position, cx);
        })
    }

    /// The column's right click menu: turn opening on hover off or on (`peek`: it is on).
    fn peek_menu(peek: bool) -> Vec<super::sidebar::SidebarRow> {
        vec![(
            if peek {
                t!("sidebar.peek_off")
            } else {
                t!("sidebar.peek_on")
            }
            .into_owned()
            .into(),
            SidebarAction::SetSidebarPeek(!peek),
        )]
    }

    /// The collapsed sidebar.
    pub(super) fn render_rail(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let horizontal = Workspace::horizontal_tabs(cx);
        let home_open = self.props.home_open;
        let toggle_hidden = Workspace::sidebar_toggle_hidden(cx);
        // The sections in the order arranged, as in the full sidebar (R-10): the tabs part them
        // into the buttons above the tabs and the ones below. Hidden sections (#323) leave the
        // rail as they leave the full sidebar.
        let runs = super::sidebar::SectionRuns::of(horizontal, cx);
        let home_hidden = super::sidebar::section_hidden(SidebarSection::Home, cx);
        let places = self.rail_places(&runs.above, home_open, false, cx);
        let below = self.rail_places(&runs.below, home_open, true, cx);
        let nav = self.rail_nav(cx);
        let sticky_home = runs.sticky_home && !home_hidden;
        // Whether anything is drawn above the tabs, which then have a rule over them.
        let above_tabs = nav.is_some() || sticky_home || !places.is_empty();
        let tabs: Vec<AnyElement> = if horizontal {
            Vec::new()
        } else {
            (0..self.props.tabs.rows.len())
                .map(|ix| self.rail_tab(ix, cx))
                .collect()
        };
        let workspaces = self.foot_workspaces(Shape::Rail, cx);
        let foot = self.rail_foot(cx);
        // What doesn't scroll, and the gaps between it all.
        let toggle = marks::on() || !toggle_hidden;
        let buttons = nav.as_ref().map_or(0, |_| 2)
            + usize::from(sticky_home)
            + usize::from(!horizontal)
            + foot.len();
        let rules = usize::from(!horizontal && above_tabs) + usize::from(!below.is_empty());
        let fixed = fixed_h(toggle, buttons, rules);
        let [places_kept, below_kept, workspaces_kept, tabs_kept] = kept_in_view(
            window.viewport_size().height - fixed,
            [places.len(), below.len(), workspaces.len(), tabs.len()],
        );
        self.rail_column(cx)
            // The toggle sits where the title row is; hidden (#948), the row goes with it, and
            // Ctrl+B or resting the pointer here expands the sidebar.
            .when(toggle, |d| {
                d.child(
                    div()
                        .h(theme::h_bar())
                        .flex_none()
                        .flex()
                        .items_center()
                        .when(toggle_hidden, |d| d.opacity(0.35))
                        .child(Workspace::sidebar_toggle(self.workspace.clone(), cx)),
                )
            })
            // Back and forward, which the full sidebar has in its title row.
            .children(nav)
            .when(sticky_home, |d| d.child(self.rail_home(home_open)))
            // Places and tabs each scroll on their own when the window is short, like the full
            // sidebar. With the tabs first there are no places above them: no empty block, so the
            // tabs follow the buttons at the top as they do in the full sidebar (#2275).
            .when(!places.is_empty(), |d| {
                d.child(super::sidebar::scrolling(
                    stacked("rail-places"),
                    places,
                    &self.rail_places_scroll,
                    list_frame(places_kept).flex_shrink(TABS_GIVE_WAY),
                ))
            })
            .when(!horizontal, |d| {
                d.children(self.rail_tab_list(
                    tabs,
                    tabs_kept,
                    above_tabs,
                    &self.rail_tabs_scroll,
                    cx,
                ))
            })
            // The sections arranged below the tabs.
            .when(!below.is_empty(), |d| {
                d.child(divider()).child(super::sidebar::scrolling(
                    stacked("rail-places-below"),
                    below,
                    &self.rail_below_scroll,
                    list_frame(below_kept).flex_shrink(TABS_GIVE_WAY),
                ))
            })
            .child(div().flex_1().min_h(theme::s_8()))
            // What the full sidebar has in its bottom row, one above the other: the workspaces,
            // which scroll on their own when the window is short, then the buttons.
            .when(!workspaces.is_empty(), |d| {
                d.child(super::sidebar::scrolling(
                    stacked("rail-workspaces")
                        .a11y(gpui::Role::Group, t!("workspaces.title")),
                    workspaces,
                    &self.rail_foot_scroll,
                    // The tabs and then the places give way first: they are many more, and the
                    // workspaces are switched between here.
                    list_frame(workspaces_kept),
                ))
            })
            .children(foot)
    }

    /// The column itself: its size, and what the pointer does anywhere on it.
    fn rail_column(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let menu = Self::peek_menu(SettingsStore::global(cx).read(cx).settings.sidebar_peek);
        div()
            .id("sidebar-rail")
            .debug_selector(|| "sidebar-rail".to_owned())
            .a11y(gpui::Role::Navigation, t!("a11y.sidebar"))
            .w(theme::rail_w())
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::s_2())
            // The last button's bottom lines up with the paper's.
            .pb(theme::paper_gap())
            // Leaving cancels a rest under way; coming in, the move says where the pointer is.
            .on_hover(self.on_window(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.rail_hovered(None, cx);
                }
            }))
            // The rest starts over with every move; a press is a pick, not a rest.
            .on_mouse_move(self.on_window(|this, e: &gpui::MouseMoveEvent, _, cx| {
                this.rail_hovered(Some(e.position.x), cx);
            }))
            // Heard before the button under the pointer takes the press.
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| {
                this.peek.bump();
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            )
    }

    /// The buttons at the bottom: the workspaces' "+", the Shelf and the Recycle Bin, and
    /// Settings last.
    fn rail_foot(&self, cx: &App) -> Vec<AnyElement> {
        let mut foot = Vec::new();
        foot.extend(self.foot_save(Shape::Rail, cx));
        foot.extend(Self::foot_items(cx).into_iter().map(|(item, hidden)| {
            let button = match item {
                crate::layout::Item::Shelf => self.foot_shelf(Shape::Rail, cx),
                _ => self.foot_recycle(Shape::Rail, cx),
            };
            div()
                .when(hidden, |d| d.opacity(0.4))
                .child(button)
                .into_any_element()
        }));
        foot.push(self.foot_settings(Shape::Rail, cx));
        foot
    }

    /// The buttons of `sections`, in their order: Home where it was moved among them, the
    /// favorites (the tiles, then the list with the Recycle Bin and the Shelf), the drives for This
    /// PC and the places of Network (#2884). The tabs aren't among them. `ruled`: there is a line
    /// right above them already.
    fn rail_places(
        &self,
        sections: &[crate::layout::Item],
        home_open: bool,
        ruled: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use crate::layout::Item;
        let mut places: Vec<AnyElement> = Vec::new();
        // A section set apart from what is above it by a line.
        let part = |places: &mut Vec<AnyElement>, section: Vec<AnyElement>| {
            let first_under_line = ruled && places.is_empty();
            if !section.is_empty() && !first_under_line {
                places.push(divider());
            }
            places.extend(section);
        };
        for section in sections {
            match section {
                Item::Home if !super::sidebar::section_hidden(SidebarSection::Home, cx) => {
                    places.push(self.rail_home(home_open));
                }
                Item::Favorites => {
                    let tiles = self.rail_tiles(cx);
                    let pins = self.rail_pins(cx);
                    if !places.is_empty() && (!tiles.is_empty() || !pins.is_empty()) {
                        places.push(divider());
                    }
                    // Only between the two: what comes after them brings its own rule.
                    let parted = !tiles.is_empty() && !pins.is_empty();
                    places.extend(tiles);
                    if parted {
                        places.push(divider());
                    }
                    places.extend(pins);
                }
                // Sections of their own since 0.13 (#1026, #1028), each where it was put.
                Item::RecycleBin
                    if !super::sidebar::section_hidden(SidebarSection::RecycleBin, cx) =>
                {
                    places.push(self.foot_recycle(Shape::Rail, cx));
                }
                Item::Shelf if !super::sidebar::section_hidden(SidebarSection::Shelf, cx) => {
                    places.push(self.foot_shelf(Shape::Rail, cx));
                }
                Item::ThisPc if !super::sidebar::section_hidden(SidebarSection::ThisPc, cx) => {
                    part(&mut places, self.rail_this_pc(cx));
                }
                Item::Network if !super::sidebar::section_hidden(SidebarSection::Network, cx) => {
                    part(&mut places, self.rail_network(cx));
                }
                _ => {}
            }
        }
        places
    }

    /// Home: open (Ctrl: in a new tab behind); while it is shown it stays, closing no tab (#581).
    fn rail_home(&self, home_open: bool) -> AnyElement {
        rail_button(
            "rail-home",
            icon(Icon::KfHome, home_open),
            &t!("home.title"),
            home_open,
        )
        .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
            if !this.ctrl_clicked_page(super::pages::PageKind::Home, e.modifiers(), window, cx) {
                this.open_home(false, window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Middle,
            self.on_window(|this, e: &MouseDownEvent, window, cx| {
                this.open_page_in_background(
                    super::pages::PageKind::Home,
                    e.modifiers.control,
                    window,
                    cx,
                );
            }),
        )
        .into_any_element()
    }

    /// The vertical tabs (scrolling on their own) and the New tab button.
    /// `keep`: how many stay in view ([`kept_in_view`]). `rule`: something is drawn above the
    /// tabs, so a line parts them from it.
    fn rail_tab_list(
        &self,
        tabs: Vec<AnyElement>,
        keep: f32,
        rule: bool,
        scroll: &gpui::ScrollHandle,
        cx: &App,
    ) -> Vec<AnyElement> {
        let rule = rule.then(divider);
        rule.into_iter()
            .chain([
                super::sidebar::scrolling(
                    stacked("rail-tabs").a11y(gpui::Role::TabList, t!("sidebar.tabs")),
                    tabs,
                    scroll,
                    list_frame(keep).flex_shrink(TABS_GIVE_WAY * TABS_GIVE_WAY),
                )
                .into_any_element(),
                rail_button(
                    "rail-new-tab",
                    icon(Icon::Plus, false),
                    &super::palette_overlay::new_tab_button_hint(cx).0,
                    false,
                )
                .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                    this.open_palette(&OpenPalette, window, cx);
                }))
                .into_any_element(),
            ])
            .collect()
    }

    /// The quick access folders, the current one lit. Those the full sidebar draws as tiles go
    /// with Favorites when it is hidden (#323, #463); hiding Home leaves them.
    fn rail_tiles(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = self.here(cx);
        let list_hidden = super::sidebar::section_hidden(SidebarSection::Favorites, cx);
        let favorites = if list_hidden {
            Vec::new()
        } else {
            self.favorites(cx)
        };
        // A folder's own icon (#274) here too, as on its tile (#808).
        let custom = self.favorite_icons(
            favorites.iter().map(|(path, ..)| path.as_path()),
            theme::icon(),
            cx,
        );
        favorites
            .into_iter()
            .zip(custom)
            .enumerate()
            .map(|(ix, ((path, label, kf_icon), custom))| {
                let here = current.as_deref() == Some(path.as_path());
                let glyph = match custom {
                    Some(image) => file_icon(image, theme::icon()),
                    None => crate::assets::tinted(
                        kf_icon,
                        theme::icon(),
                        if here {
                            theme::signal()
                        } else {
                            theme::text_muted()
                        },
                    )
                    .into_any_element(),
                };
                self.rail_folder(("rail-tile", ix), glyph, &label, path, (here, true), cx)
            })
            .collect()
    }

    /// A button that opens a folder here (middle click: in a new tab). Files dropped on it go
    /// into the folder, and a drag resting on it opens it, as the drop policy says.
    fn rail_folder(
        &self,
        id: impl Into<ElementId>,
        icon_el: AnyElement,
        label: &str,
        path: PathBuf,
        (here, favorite): (bool, bool),
        cx: &App,
    ) -> AnyElement {
        let place = DropPlace::folder(
            path.as_path(),
            Role::Rail,
            Workspace::tab_target(&self.workspace),
        )
        .key(format!("rail:{}", path.display()));
        let (open, background) = (path.clone(), path);
        rail_button(id, icon_el, label, here)
            .children(place.spring_bar(cx))
            .drop_target(place)
            .when(favorite, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    self.favorite_menu_on_click(open.clone()),
                )
            })
            .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                this.open_clicked(open.clone(), e.modifiers(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(move |this, e: &MouseDownEvent, window, cx| {
                    this.open_middle_clicked(background.clone(), e.modifiers, window, cx);
                }),
            )
            .into_any_element()
    }

    /// Right click on a favorite's button: its menu, the one the tile and the list row open, so a
    /// favorite can be taken off the list from the collapsed sidebar too.
    fn favorite_menu_on_click(
        &self,
        path: PathBuf,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        self.on_window(move |this, e: &MouseDownEvent, window, cx| {
            let items = this.folder_menu(&path, super::sidebar::MenuFor::Favorite, cx);
            this.open_folder_menu(e.position, items, false, window, cx);
        })
    }

    /// A favorite that is a file (#348): its `own` icon or its type's; a click opens it
    /// (`open_clicked`), and nothing is dropped into it, but into a zip (#1490).
    fn rail_pin_file(
        &self,
        ix: usize,
        path: PathBuf,
        label: &str,
        own: Option<Arc<gpui::RenderImage>>,
    ) -> AnyElement {
        let zip = into_zip(&path).map(|zip| {
            let tab = Workspace::tab_target(&self.workspace);
            DropPlace::folder(zip, Role::FavoriteZip, tab)
                .key(format!("rail-zip:{}", path.display()))
        });
        rail_button(
            ("rail-pin", ix),
            own.map_or_else(
                || path_icon(&path, theme::icon()),
                |icon| file_icon(icon, theme::icon()),
            ),
            label,
            false,
        )
        .when_some(zip, TakesDrops::drop_target)
        .on_mouse_down(
            MouseButton::Right,
            self.favorite_menu_on_click(path.clone()),
        )
        .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
            this.open_clicked(path.clone(), e.modifiers(), window, cx);
        }))
        .into_any_element()
    }

    /// The pinned list: pinned folders and files. None with Favorites hidden (#323), as in the
    /// full sidebar. The Recycle Bin and the Shelf are sections of their own (#1026). A line parts
    /// the groups (#1272); one folded in the full sidebar has its favorites here all the same, as
    /// there is no title here to open it by.
    fn rail_pins(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let groups: Vec<usize> = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            (0..settings.favorite_groups.len())
                .map(|group| settings.group_start(group))
                .collect()
        };
        // Named first, with the settings borrowed rather than the names copied on every frame:
        // drawing the buttons needs `cx` to itself.
        let pinned: Vec<(PathBuf, String, bool, Option<PlaceKind>)> = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let places = self.places(cx);
            if settings.is_hidden(SidebarSection::Favorites) {
                Vec::new()
            } else {
                // A favorite's own name (#259) shows here too, and its place's icon: Downloads
                // keeps its own, as in the list (#1400).
                settings
                    .pinned
                    .iter()
                    .map(|path| {
                        let label = favorite_label(settings, places, path);
                        let kind = places.iter().find(|p| p.path == *path).map(|p| p.kind);
                        (path.clone(), label, settings.is_favorite_file(path), kind)
                    })
                    .collect()
            }
        };
        // A folder's own icon (#274) here too, as in the list (#1162), and a program's.
        let own = self.favorite_icons(
            pinned.iter().map(|(path, ..)| path.as_path()),
            theme::icon(),
            cx,
        );
        let current = self.here(cx);
        let mut out = Vec::new();
        for (ix, ((path, label, file, kind), own)) in pinned.into_iter().zip(own).enumerate() {
            if ix > 0 && groups.contains(&ix) {
                out.push(divider());
            }
            if file {
                // A file (#348): a click opens it (`open_clicked`), and nothing is dropped into
                // it, but into a zip (#1490).
                out.push(self.rail_pin_file(ix, path, &label, own));
                continue;
            }
            let here = current.as_deref() == Some(path.as_path());
            let color = if here {
                theme::signal()
            } else {
                theme::text_muted()
            };
            let (glyph, tag) = match (own, kind) {
                (Some(image), _) => (file_icon(image, theme::icon()), None),
                (None, kind) => {
                    let icon = kind.map_or_else(|| crate::assets::folder_glyph(&path), place_icon);
                    (
                        crate::assets::place_visual(&path, icon, theme::icon(), color),
                        Some(icon),
                    )
                }
            };
            // Named by what it shows (`None`: the folder's own picture), for the tests (#1400).
            let glyph = div()
                .flex_none()
                .debug_selector({
                    let label = label.clone();
                    move || format!("rail-pin-icon {label} {tag:?}")
                })
                .child(glyph)
                .into_any_element();
            out.push(self.rail_folder(("rail-pin", ix), glyph, &label, path, (here, true), cx));
        }
        out
    }

    /// The places under This PC: the drives as their letters, and the Linux distributions, phones
    /// and cloud folders as their icons. The mapped drives too while Network is hidden.
    fn rail_this_pc(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mapped = super::sidebar::section_hidden(SidebarSection::Network, cx);
        // The places the full sidebar lists there (a Linux distribution, a phone, a cloud folder as
        // well as the drives, #2270), except the user folder, which the folders above have.
        let listed = self.rail_places_of(cx, |kind| {
            super::sidebar::in_this_pc(kind, mapped) && !matches!(kind, PlaceKind::Folder(_))
        });
        self.draw_rail_places("rail-drive", listed, false, cx)
    }

    /// The places under Network (#2884), all that the full sidebar lists there: the mapped drives as
    /// their letters, then the shares and the saved locations, which share an icon and so have the
    /// start of their names under it.
    fn rail_network(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut listed = self.rail_places_of(cx, super::sidebar::in_network_section);
        if let Some(view) = &self.props.view {
            let store = SettingsStore::global(cx).read(cx);
            let locations = crate::place_names::network_locations(store, &view.read(cx).places);
            listed.extend(
                locations
                    .into_iter()
                    .map(|(path, label)| (path, label, Icon::NetDrive)),
            );
        }
        self.draw_rail_places("rail-network", listed, true, cx)
    }

    /// The places of the kinds that `belongs` lists, in the order arranged, with their names and
    /// icons; not one taken off the sidebar on its own (#670).
    fn rail_places_of(
        &self,
        cx: &mut App,
        belongs: impl Fn(PlaceKind) -> bool,
    ) -> Vec<(PathBuf, String, Icon)> {
        let Some(view) = &self.props.view else {
            return Vec::new();
        };
        let settings = &SettingsStore::global(cx).read(cx).settings;
        crate::layout::places::arranged(&view.read(cx).places, settings)
            .into_iter()
            .filter(|p| belongs(p.kind) && !settings.is_place_hidden(&p.path))
            .map(|place| {
                let label = crate::place_names::place_label(&settings.place_names, place);
                (place.path.clone(), label, place_icon(place.kind))
            })
            .collect()
    }

    /// The buttons of `places`: a drive is its letter, what has none its icon, with the start of
    /// its name under it where they are `named`.
    fn draw_rail_places(
        &self,
        id: &'static str,
        places: Vec<(PathBuf, String, Icon)>,
        named: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let current = self.here(cx);
        places
            .into_iter()
            .enumerate()
            .map(|(ix, (path, label, icon))| {
                let here = current.as_deref() == Some(path.as_path());
                // A mapped drive that isn't connected is dimmed, and its name says so (#1972).
                let state = crate::drive_looks::state_text(&path);
                let color = if here {
                    theme::text()
                } else if state.is_some() {
                    theme::text_disabled()
                } else {
                    theme::text_muted()
                };
                let short = named.then(|| crate::place_names::short_name(&label));
                let label = crate::a11y::item_label(&label, state.as_slice());
                // A drive is its letter; what has none (a network place, #2548) is its icon.
                let letter = crate::place_names::drive_letter(&path);
                let text = |text: String| {
                    div()
                        .text_size(theme::fs_12())
                        .line_height(gpui::relative(theme::LH_TIGHT))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(color)
                        .whitespace_nowrap()
                        .child(text)
                };
                let glyph = match letter {
                    Some(letter) => text(format!("{letter}:")).into_any_element(),
                    None => div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(crate::assets::place_visual(
                            &path,
                            icon,
                            theme::icon(),
                            color,
                        ))
                        .children(short.clone().map(text))
                        .into_any_element(),
                };
                // Named by what it shows, for the tests.
                let glyph = div()
                    .flex_none()
                    .debug_selector({
                        let label = label.clone();
                        let short = short.filter(|_| letter.is_none()).unwrap_or_default();
                        move || {
                            format!("rail-drive-icon {label} {letter:?} {short}")
                                .trim_end()
                                .to_owned()
                        }
                    })
                    .child(glyph)
                    .into_any_element();
                self.rail_folder((id, ix), glyph, &label, path, (here, false), cx)
            })
            .collect()
    }

    /// Back and forward for the active tab, dimmed when there is nowhere to go.
    fn rail_nav(&self, cx: &App) -> Option<gpui::Div> {
        use crate::explorer::{GoBack, GoForward};
        // Each where it was put in the sidebar's top row (#707), not where it is in the panes'
        // bars, and not when it was hidden (#948).
        let (back_here, forward_here) = SettingsStore::try_global(cx).map_or((true, true), |s| {
            let s = &s.read(cx).settings;
            let at = |item| {
                crate::layout::nav_item_place(item, s) == crate::settings::NavPlace::SidebarTop
                    && !crate::layout::is_hidden(item, s)
            };
            (
                at(crate::layout::Item::Back),
                at(crate::layout::Item::Forward),
            )
        });
        if !back_here && !forward_here {
            return None;
        }
        let view = self.props.view.clone()?;
        let (can_back, can_forward, _) = view.read(cx).nav_state();
        let button = |id: &'static str, glyph: Icon, label: String, enabled: bool| {
            div()
                .id(id)
                .a11y_button(label.clone())
                .a11y_disabled(!enabled)
                .size(px(BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_8())
                .when(enabled, |d| {
                    d.cursor_pointer().hover(|s| s.bg(theme::wash()))
                })
                .child(
                    svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(if enabled {
                            theme::text_muted()
                        } else {
                            theme::text_disabled()
                        }),
                )
                .tooltip(crate::workspace::tooltip(label))
        };
        let forward_view = view.clone();
        let (back_tip, forward_tip) = self.props.nav_tips.clone();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .when(back_here, |d| {
                    d.child(
                        button("rail-back", Icon::ArrowLeft, back_tip, can_back)
                            .on_click(move |_, window, cx| {
                                view.update(cx, |e, cx| e.go_back(&GoBack, window, cx));
                            })
                            .on_mouse_down(MouseButton::Right, self.history_menu(true)),
                    )
                })
                .when(forward_here, |d| {
                    d.child(
                        button("rail-forward", Icon::ArrowRight, forward_tip, can_forward)
                            .on_click(move |_, window, cx| {
                                forward_view
                                    .update(cx, |e, cx| e.go_forward(&GoForward, window, cx));
                            })
                            .on_mouse_down(MouseButton::Right, self.history_menu(false)),
                    )
                }),
        )
    }

    /// One vertical tab in the rail: its folder or page icon, its name on hover.
    fn rail_tab(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let tabs = &self.props.tabs;
        let Some(tab) = tabs.rows.get(ix) else {
            return div().into_any_element();
        };
        let active = ix == tabs.active;
        let title = tab.titles.get(tab.active_pane).cloned().unwrap_or_default();
        let icon_el = if let Some(page_icon) = tab.page {
            icon(page_icon, active)
        } else {
            // The folder's own icon, as on the tab (#1176).
            let custom = self.tab_icons(tab, cx).get(tab.active_pane).cloned();
            Self::tab_icon(tab, tab.active_pane, custom.flatten())
        };
        rail_button(("rail-tab", ix), icon_el, &title, active)
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                this.activate(ix, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(move |this, _: &MouseDownEvent, window, cx| {
                    // Pinned tabs don't close by accident, as in the full sidebar.
                    if !this.tabs.get(ix).is_some_and(|t| t.pinned) {
                        this.close_tab(ix, window, cx);
                    }
                }),
            )
            .into_any_element()
    }

    /// The full sidebar over the content while the collapsed one is open (painted after the panes,
    /// so it covers them). It slides out from behind the column and back into it when the pointer
    /// leaves (or the sidebar was just collapsed), fading like the other panels over the content.
    pub(super) fn render_peek(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !theme::sidebar_collapsed() {
            return None;
        }
        let frame = || {
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(theme::sidebar_full_width())
        };
        if self.peek.open {
            let body = self.peek_body(cx);
            return Some(
                deferred(
                    frame()
                        .id("sidebar-peek")
                        .debug_selector(|| "sidebar-peek".to_owned())
                        .occlude()
                        // The window's own listener doesn't see moves over this cover: coming back
                        // here must still cancel a pending close.
                        .on_mouse_move(self.on_window(|this, e: &MouseMoveEvent, _, cx| {
                            this.peek_pointer_moved(e, cx);
                        }))
                        .child(Self::peek_entering(body)),
                )
                .with_priority(1)
                .into_any_element(),
            );
        }
        let serial = self.peek.ghost?;
        let body = self.peek_body(cx);
        let travel = Workspace::drawer_travel();
        Some(
            deferred(
                frame()
                    .debug_selector(|| "sidebar-leaving".to_owned())
                    .child(gpui::AnimationExt::with_animation(
                        body,
                        ElementId::NamedInteger("sidebar-peek-out".into(), serial),
                        crate::motion::exit(),
                        move |el, t| crate::motion::slide_out(el, t, -travel, 0.),
                    ))
                    // Inert while it fades: a cover takes the pointer.
                    .child(
                        div()
                            .id("sidebar-peek-cover")
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .occlude(),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// The open-over-the-content sidebar sliding out from behind the column of icons, its right
    /// edge starting at the column's ([`motion::drawer`](crate::motion::drawer)).
    fn peek_entering(body: gpui::Div) -> AnyElement {
        if !crate::motion::enabled() {
            return body.into_any_element();
        }
        let travel = Workspace::drawer_travel();
        gpui::AnimationExt::with_animation(
            body,
            "sidebar-peek-in",
            crate::motion::drawer(),
            move |el, t| crate::motion::slide_in(el, t, -travel, 0.),
        )
        .into_any_element()
    }

    fn peek_body(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame_solid())
            .border_r_1()
            .border_color(theme::line())
            .shadow(theme::elev_float())
            .children(self.render_brand_row(cx))
            .children(
                Self::home_sticky(cx)
                    .then(|| self.render_home_button(false, cx))
                    .flatten(),
            )
            .child(self.render_places_and_tabs(cx))
    }
}

/// The new-version dot on the Settings button.
pub(super) fn update_dot(cx: &App) -> Option<AnyElement> {
    crate::update::UpdateState::has_news(cx).then(|| {
        div()
            .absolute()
            .top(crate::theme::scaled_px(6.))
            .right(crate::theme::scaled_px(6.))
            .size(crate::theme::scaled_px(7.))
            .rounded(theme::R_FULL)
            .bg(theme::signal())
            .into_any_element()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_columns_keep_fewer_buttons() {
        let room = |n: f32| (px(BUTTON) + theme::s_2()) * n;
        assert_eq!(kept_in_view(room(8.), [9, 0, 5, 3]), [2., 0., 2., 2.]);
        assert_eq!(kept_in_view(room(8.), [1, 0, 1, 1]), [1., 0., 1., 1.]);
        assert_eq!(kept_in_view(room(5.), [9, 0, 5, 3]), [1., 0., 2., 2.]);
        assert_eq!(kept_in_view(room(3.), [9, 0, 5, 3]), [1., 0., 1., 1.]);
        assert_eq!(kept_in_view(room(2.), [9, 0, 5, 3]), [0., 0., 1., 1.]);
        assert_eq!(kept_in_view(px(0.), [9, 9, 5, 3]), [0., 0., 1., 1.]);
    }
}
