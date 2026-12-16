//! The collapsed sidebar (#91, #122): a narrow column of icons, toggled with Ctrl+B or the button at
//! its top. Home, the quick access folders, the pinned folders, the Recycle Bin and the Shelf, the
//! drives (as their letters), the vertical tabs and Settings stay one click away, with their names
//! on hover.
//!
//! Resting the pointer at the window's left edge, beside the column's buttons, opens the full
//! sidebar over the content until the pointer leaves it, like a browser's collapsed vertical tabs
//! (right click the column to turn that off). Only the edge: resting on the buttons, on the way
//! to one of them, opened it by accident (#1154). Clicking the Shelf opens it the same way, since
//! its items need the full width.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, DispatchPhase, ElementId, MouseButton, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, Window, canvas, deferred, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::sidebar::{Sidebar, SidebarAction, display_name, place_icon};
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
    held: bool,
    /// The open-over-the-content sidebar just closed and fades out (serial, for the animation id).
    ghost: Option<u64>,
    ghost_task: Option<gpui::Task<()>>,
}

impl Peek {
    /// The full sidebar is open over the collapsed one.
    pub(super) const fn is_open(&self) -> bool {
        self.open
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

    /// No hover change came after the one that gave `ticket`.
    const fn is_current(&self, ticket: u64) -> bool {
        self.hover == ticket
    }
}

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::{Role, Target as DropTarget};
use crate::explorer::{DropPlace, Explorer, TakesDrops as _, kind_icon, path_icon};
use crate::settings::{SettingsStore, SidebarSection};
use crate::shell::PlaceKind;
use crate::theme;
use arke_core::filetype::FileKind;

/// Side of a rail button.
const BUTTON: f32 = 36.;

/// Height of `n` buttons stacked with their gaps.
fn buttons_h(n: f32) -> gpui::Pixels {
    px(BUTTON) * n + theme::s_2() * (n - 1.).max(0.)
}
/// How long the pointer must rest, still, on the column before the full sidebar opens over the
/// content. Moving restarts it and a click cancels it: someone heading for a drive or a tab gets
/// there and clicks without the sidebar opening under the pointer. A quarter of a second: half a
/// second felt like waiting for it (#511, #520).
pub(super) const PEEK_OPEN: Duration = Duration::from_millis(250);
/// The strip along the window's left edge where resting opens the sidebar (#1154), at 100%:
/// narrower than the margin left of the column's buttons (8 px), so it never takes a pointer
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
        .size(px(BUTTON))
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

/// "C:" for `C:\`; the root's own text otherwise.
fn drive_letter(root: &Path) -> String {
    let text = root.to_string_lossy();
    text.trim_end_matches('\\').to_owned()
}

impl Workspace {
    /// Ctrl+B or the sidebar button: the setting is kept, so the next window starts the same way.
    pub(super) fn toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let collapsing = !theme::sidebar_collapsed();
        self.collapse_sidebar(collapsing, true, window, cx);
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
            s.peek.held = false;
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
        self.sidebar.update(cx, |s, _| {
            s.peek.bump();
            s.peek.open = true;
            s.peek.held = true;
        });
        cx.notify();
    }

    /// The rename ended: the full sidebar opened for it goes back into the column.
    pub(super) fn end_rename_peek(&mut self, cx: &mut Context<Self>) {
        let held = self
            .sidebar
            .update(cx, |s, _| std::mem::take(&mut s.peek.held));
        if held && self.sidebar.read(cx).peek.open {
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
    pub(super) fn sidebar_toggle(ws: gpui::WeakEntity<Self>) -> gpui::Stateful<gpui::Div> {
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
            .aria_keyshortcuts("Ctrl+B")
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
            .tooltip_below(format!("{label} (Ctrl+B)"))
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

    /// Whether `x` (in the window) is in the strip along the window's left edge where resting
    /// opens the collapsed sidebar ([`PEEK_EDGE`]).
    fn at_peek_edge(x: gpui::Pixels) -> bool {
        x < theme::scaled_px(PEEK_EDGE)
    }

    /// The pointer moved over or left the column: open the full sidebar over the content once it
    /// has rested, still, at the window's edge (`at_edge`) for a moment (when that is on). Moving
    /// again, moving off the edge, clicking or leaving before then cancels it.
    fn rail_hovered(&mut self, at_edge: bool, cx: &mut Context<Self>) {
        let ticket = self.sidebar.update(cx, |s, _| s.peek.bump());
        if !at_edge
            || self.sidebar.read(cx).peek.open
            || !SettingsStore::global(cx).read(cx).settings.sidebar_peek
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PEEK_OPEN).await;
            let _ = this.update(cx, |this, cx| {
                if this.sidebar.read(cx).peek.is_current(ticket) && theme::sidebar_collapsed() {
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
        if !peek.open || peek.held {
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
        if !sidebar.peek.open || sidebar.peek.held || sidebar.favorite_drag.pin_dragging {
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
                        t!("nav.refresh"),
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
            let toggle = Workspace::sidebar_toggle(self.workspace.clone());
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
                t!("nav.back"),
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

    /// The collapsed sidebar.
    pub(super) fn render_rail(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let horizontal = Workspace::horizontal_tabs(cx);
        let home_open = self.props.home_open;
        let settings_open = self.props.settings_open;
        let peek = SettingsStore::global(cx).read(cx).settings.sidebar_peek;
        let toggle_hidden = Workspace::sidebar_toggle_hidden(cx);
        // The sections in the order arranged, as in the full sidebar (R-10): the tabs part them
        // into the buttons above the tabs and the ones below. Hidden sections (#323) leave the
        // rail as they leave the full sidebar.
        let runs = super::sidebar::SectionRuns::of(horizontal, cx);
        let home_hidden = super::sidebar::section_hidden(SidebarSection::Home, cx);
        let places = self.rail_places(&runs.above, home_open, cx);
        let below = self.rail_places(&runs.below, home_open, cx);
        let tabs: Vec<AnyElement> = if horizontal {
            Vec::new()
        } else {
            (0..self.props.tabs.rows.len())
                .map(|ix| self.rail_tab(ix))
                .collect()
        };
        let menu = vec![(
            if peek {
                t!("sidebar.peek_off")
            } else {
                t!("sidebar.peek_on")
            }
            .into_owned()
            .into(),
            SidebarAction::SetSidebarPeek(!peek),
        )];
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
                    this.rail_hovered(false, cx);
                }
            }))
            // The rest starts over with every move, and only counts at the window's edge (#1154);
            // a press is a pick, not a rest.
            .on_mouse_move(self.on_window(|this, e: &gpui::MouseMoveEvent, _, cx| {
                this.rail_hovered(Workspace::at_peek_edge(e.position.x), cx);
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
            // The toggle sits where the title row is; hidden (#948), the row goes with it, and
            // Ctrl+B or resting the pointer at the window's edge expands the sidebar.
            .when(marks::on() || !toggle_hidden, |d| {
                d.child(
                    div()
                        .h(theme::h_bar())
                        .flex_none()
                        .flex()
                        .items_center()
                        .when(toggle_hidden, |d| d.opacity(0.35))
                        .child(Workspace::sidebar_toggle(self.workspace.clone())),
                )
            })
            // Back and forward, which the full sidebar has in its title row.
            .children(self.rail_nav(cx))
            .when(runs.sticky_home && !home_hidden, |d| {
                d.child(self.rail_home(home_open))
            })
            // Places and tabs each scroll on their own when the window is short, like the full
            // sidebar.
            .child(super::sidebar::scrolling(
                div()
                    .id("rail-places")
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::s_2()),
                places,
                &self.rail_places_scroll,
                div().w_full().flex_initial().min_h(buttons_h(2.)),
            ))
            .when(!horizontal, |d| {
                d.children(self.rail_tab_list(tabs, &self.rail_tabs_scroll))
            })
            // The sections arranged below the tabs.
            .when(!below.is_empty(), |d| {
                d.child(divider()).child(super::sidebar::scrolling(
                    div()
                        .id("rail-places-below")
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(theme::s_2()),
                    below,
                    &self.rail_below_scroll,
                    div().w_full().flex_initial().min_h(buttons_h(2.)),
                ))
            })
            .child(div().flex_1().min_h(theme::s_8()))
            .child(self.rail_settings(settings_open, cx))
    }

    /// The buttons of `sections`, in their order: Home where it was moved among them, the
    /// favorites (the tiles, then the list with the Recycle Bin and the Shelf), the drives for This
    /// PC; Network and the tabs have none here.
    fn rail_places(
        &self,
        sections: &[crate::layout::Item],
        home_open: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use crate::layout::Item;
        let mut places: Vec<AnyElement> = Vec::new();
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
                    let had_tiles = !tiles.is_empty();
                    places.extend(tiles);
                    if had_tiles {
                        places.push(divider());
                    }
                    places.extend(pins);
                }
                // Sections of their own since 0.13 (#1026, #1028), each where it was put.
                Item::RecycleBin
                    if !super::sidebar::section_hidden(SidebarSection::RecycleBin, cx) =>
                {
                    places.push(self.rail_recycle());
                }
                Item::Shelf if !super::sidebar::section_hidden(SidebarSection::Shelf, cx) => {
                    places.push(self.rail_shelf(cx));
                }
                Item::ThisPc if !super::sidebar::section_hidden(SidebarSection::ThisPc, cx) => {
                    let drives = self.rail_drives(cx);
                    if !drives.is_empty() {
                        places.push(divider());
                        places.extend(drives);
                    }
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

    /// Settings, with a dot for a new version where the full sidebar shows "Update available".
    fn rail_settings(&self, settings_open: bool, cx: &App) -> AnyElement {
        rail_button(
            "rail-settings",
            icon(Icon::Settings, settings_open),
            &t!("settings.title"),
            settings_open,
        )
        .children(update_dot(cx))
        .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
            if this.ctrl_clicked_page(super::pages::PageKind::Settings, e.modifiers(), window, cx) {
                return;
            }
            if settings_open {
                this.close_settings(&super::settings_panel::CloseSettings, window, cx);
            } else {
                this.open_settings(&super::settings_panel::OpenSettings, window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Middle,
            self.on_window(|this, e: &MouseDownEvent, window, cx| {
                this.open_page_in_background(
                    super::pages::PageKind::Settings,
                    e.modifiers.control,
                    window,
                    cx,
                );
            }),
        )
        .into_any_element()
    }

    /// The vertical tabs (scrolling on their own) and the New tab button.
    fn rail_tab_list(&self, tabs: Vec<AnyElement>, scroll: &gpui::ScrollHandle) -> [AnyElement; 3] {
        // Up to two tabs stay in view however short the window gets; one tab keeps only its own
        // height, leaving the rest to the places above.
        let keep = tabs.len().clamp(1, 2) as f32;
        [
            divider(),
            super::sidebar::scrolling(
                div()
                    .id("rail-tabs")
                    .a11y(gpui::Role::TabList, t!("sidebar.tabs"))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::s_2()),
                tabs,
                scroll,
                div()
                    .w_full()
                    .flex_initial()
                    .flex_shrink(super::sidebar::TABS_GIVE_WAY)
                    .min_h(buttons_h(keep)),
            )
            .into_any_element(),
            rail_button(
                "rail-new-tab",
                icon(Icon::Plus, false),
                &t!("sidebar.new_tab"),
                false,
            )
            .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                this.open_palette(&OpenPalette, window, cx);
            }))
            .into_any_element(),
        ]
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
                    Some(image) => gpui::img(image)
                        .size(theme::icon())
                        .flex_none()
                        .object_fit(gpui::ObjectFit::Contain)
                        .into_any_element(),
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
                self.rail_folder(("rail-tile", ix), glyph, &label, path, here, cx)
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
        here: bool,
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

    /// The pinned list: pinned folders and files. None with Favorites hidden (#323), as in the
    /// full sidebar. The Recycle Bin and the Shelf are sections of their own (#1026).
    fn rail_pins(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
                        let label = settings
                            .favorite_names
                            .get(&crate::place_names::key(path))
                            .cloned()
                            .unwrap_or_else(|| display_name(path));
                        let kind = places.iter().find(|p| p.path == *path).map(|p| p.kind);
                        (path.clone(), label, settings.is_favorite_file(path), kind)
                    })
                    .collect()
            }
        };
        // A folder's own icon (#274) here too, as in the list (#1162). Files have none.
        let mut custom = self
            .favorite_icons(
                pinned
                    .iter()
                    .filter(|(_, _, file, _)| !file)
                    .map(|(path, ..)| path.as_path()),
                theme::icon(),
                cx,
            )
            .into_iter();
        let current = self.here(cx);
        let mut out = Vec::new();
        for (ix, (path, label, file, kind)) in pinned.into_iter().enumerate() {
            if file {
                // A file (#348): its type's icon; a click opens it (`open_clicked`), and nothing
                // is dropped into it.
                out.push(
                    rail_button(
                        ("rail-pin", ix),
                        path_icon(&path, theme::icon()),
                        &label,
                        false,
                    )
                    .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                        this.open_clicked(path.clone(), e.modifiers(), window, cx);
                    }))
                    .into_any_element(),
                );
                continue;
            }
            let here = current.as_deref() == Some(path.as_path());
            let color = if here {
                theme::signal()
            } else {
                theme::text_muted()
            };
            let (glyph, tag) = match (custom.next().flatten(), kind) {
                (Some(image), _) => (
                    gpui::img(image)
                        .size(theme::icon())
                        .flex_none()
                        .object_fit(gpui::ObjectFit::Contain)
                        .into_any_element(),
                    None,
                ),
                (None, Some(PlaceKind::Drive { .. })) => (
                    crate::assets::drive_icon(Icon::Drive, theme::icon(), color, &path),
                    Some(Icon::Drive),
                ),
                (None, Some(kind)) => {
                    let icon = place_icon(kind);
                    (
                        crate::assets::tinted(icon, theme::icon(), color),
                        Some(icon),
                    )
                }
                (None, None) => (
                    kind_icon(FileKind::Folder, theme::icon()),
                    Some(Icon::Folder),
                ),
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
            out.push(self.rail_folder(("rail-pin", ix), glyph, &label, path, here, cx));
        }
        out
    }

    /// The Recycle Bin: opens it (Ctrl or middle click: a new tab); files dropped on it are
    /// recycled (Shift: deleted permanently).
    fn rail_recycle(&self) -> AnyElement {
        let open = self.props.recycle_open;
        rail_button(
            "rail-recycle",
            icon(Icon::Trash, open),
            &t!("recycle.title"),
            open,
        )
        .drop_target(DropPlace::new(
            DropTarget::RecycleBin,
            Workspace::tab_target(&self.workspace),
        ))
        .on_click(self.on_window(|this, e: &ClickEvent, window, cx| {
            if !this.ctrl_clicked_page(super::pages::PageKind::Recycle, e.modifiers(), window, cx) {
                this.open_recycle(false, window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Middle,
            self.on_window(|this, e: &MouseDownEvent, window, cx| {
                this.open_page_in_background(
                    super::pages::PageKind::Recycle,
                    e.modifiers.control,
                    window,
                    cx,
                );
            }),
        )
        .into_any_element()
    }

    /// The Shelf: files dropped on it join the shelf; a click opens the full sidebar with the
    /// shelf's items, which need its width.
    fn rail_shelf(&self, cx: &mut App) -> AnyElement {
        let held = crate::shelf::ShelfStore::global(cx).read(cx).shelf().len();
        rail_button(
            "rail-shelf",
            icon(Icon::Shelf, false),
            &t!("shelf.title"),
            false,
        )
        .when(held > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(2.))
                    .right(px(1.))
                    .min_w(crate::theme::scaled_px(14.))
                    .h(crate::theme::scaled_px(14.))
                    .px(crate::theme::scaled_px(3.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::R_FULL)
                    .bg(theme::wash_strong())
                    .text_size(theme::fs_11())
                    .text_color(theme::text_muted())
                    .child(arke_core::format::format_count(held)),
            )
        })
        // Files dropped on it join the shelf.
        .drop_target(Workspace::shelf_drop_place(
            "rail-shelf",
            self.workspace.clone(),
        ))
        .on_click(self.on_window(|this, _: &ClickEvent, _, cx| {
            if !this.sidebar.read(cx).shelf_open {
                this.toggle_shelf(cx);
            }
            this.sidebar.update(cx, |s, _| s.peek.bump());
            this.sidebar.update(cx, |s, _| s.peek.open = true);
            cx.notify();
        }))
        .into_any_element()
    }

    /// The drives, local and network, as their letters.
    fn rail_drives(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = self.here(cx);
        let Some(view) = self.props.view.clone() else {
            return Vec::new();
        };
        // Named first, with the places and the names borrowed rather than copied on every frame:
        // drawing the buttons needs `cx` to itself.
        let drives: Vec<(PathBuf, String)> = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let names = &settings.place_names;
            view.read(cx)
                .places
                .iter()
                // Not one taken off the sidebar on its own (#670).
                .filter(|p| {
                    matches!(p.kind, PlaceKind::Drive { .. }) && !settings.is_place_hidden(&p.path)
                })
                .map(|place| {
                    let label = crate::place_names::place_label(names, place);
                    (place.path.clone(), label)
                })
                .collect()
        };
        drives
            .into_iter()
            .enumerate()
            .map(|(ix, (path, label))| {
                let here = current.as_deref() == Some(path.as_path());
                let letter = div()
                    .text_size(theme::fs_12())
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if here {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .child(drive_letter(&path))
                    .into_any_element();
                self.rail_folder(("rail-drive", ix), letter, &label, path, here, cx)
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
    fn rail_tab(&self, ix: usize) -> AnyElement {
        let tabs = &self.props.tabs;
        let Some(tab) = tabs.rows.get(ix) else {
            return div().into_any_element();
        };
        let active = ix == tabs.active;
        let title = tab.titles.get(tab.active_pane).cloned().unwrap_or_default();
        let icon_el = match tab.page {
            Some(page_icon) => icon(page_icon, active),
            None => kind_icon(FileKind::Folder, theme::icon()),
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
            .child(self.render_sidebar_footer(cx))
    }
}

/// The new-version dot on the Settings button.
fn update_dot(cx: &App) -> Option<AnyElement> {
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
