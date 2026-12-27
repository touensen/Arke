// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A dialog over the window: the veil that keeps the rest from being used, and the panel with its
//! title, message, content and buttons.

use gpui::{
    AnimationExt as _, AnyElement, App, ElementId, FocusHandle, Interactivity, KeyBinding,
    MouseButton, MouseDownEvent, Pixels, Role, SharedString, Size, Stateful, StyleRefinement,
    Window, actions, div, prelude::*, svg,
};

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::chrome::ChromeExt as _;
use crate::motion;
use crate::theme::{self, UiFont as _};

actions!(
    dialog,
    [
        /// Moves the keyboard to the dialog's next control, staying in the dialog.
        DialogNext,
        /// Moves the keyboard to the dialog's previous control, staying in the dialog.
        DialogPrev
    ]
);

/// The veil's key context: Tab and Shift+Tab stay in the dialog under it.
const CONTEXT: &str = "ArkeDialog";

/// The key context of a dialog's button bar ([`super::DialogButtons`]); a row of other buttons in
/// a dialog wears it too, so Enter presses the one with the keyboard there.
pub const BUTTONS_CONTEXT: &str = "ArkeDialogButtons";

/// Tab and Shift+Tab inside a dialog: from control to control, round inside the dialog (#322).
/// Enter on one of its buttons presses that button: the dialog's own Enter (its default button)
/// and anything bound to Enter behind it are left out there.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", DialogNext, Some(CONTEXT)),
        KeyBinding::new("shift-tab", DialogPrev, Some(CONTEXT)),
        KeyBinding::new("enter", gpui::NoAction {}, Some(BUTTONS_CONTEXT)),
    ]);
}

/// What the app gives the dialogs to follow Windows' "move the pointer to the default button"
/// setting: arke-ui doesn't call the system itself. Install it once with [`set_snap_to_default`].
#[derive(Clone, Copy)]
pub struct SnapToDefault {
    /// Whether the setting is on, asked each time a dialog opens, never remembered.
    pub enabled: fn() -> bool,
    /// Puts the pointer at a point on the screen, in physical pixels.
    pub move_to: fn(i32, i32),
}

impl gpui::Global for SnapToDefault {}

/// Makes every [`Dialog`] that opens move the pointer to its default button (the filled one of its
/// [`super::DialogButtons`]) when `snap.enabled` says so.
pub fn set_snap_to_default(cx: &mut App, snap: SnapToDefault) {
    cx.set_global(snap);
}

/// Where the button bar drew its default button this frame, for the dialog around it.
#[derive(Default)]
pub(super) struct DefaultButton(pub(super) Option<gpui::Bounds<Pixels>>);

impl gpui::Global for DefaultButton {}

/// Once, as a dialog first draws: moves the pointer to the center of its default button, if the
/// setting is on and the window has the focus (a dialog opening behind another program leaves the
/// pointer alone). Runs after the dialog's children are laid out, so the button's bounds are known.
fn snap_once(opened: &gpui::Entity<bool>, window: &Window, cx: &mut App) {
    if *opened.read(cx) {
        return;
    }
    opened.update(cx, |opened, _| *opened = true);
    let Some(snap) = cx.try_global::<SnapToDefault>().copied() else {
        return;
    };
    let Some(bounds) = cx.try_global::<DefaultButton>().and_then(|button| button.0) else {
        return;
    };
    if !window.is_window_active() || !(snap.enabled)() {
        return;
    }
    let (x, y) = crate::popup::to_screen(window, bounds.center());
    (snap.move_to)(x, y);
}

/// How wide a [`Dialog`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogWidth {
    /// [`theme::dialog_w`]: a dialog that asks a question or for one thing (a confirmation, a
    /// password).
    #[default]
    Message,
    /// [`theme::dialog_w_wide`]: a dialog with a form or a list.
    Form,
}

/// What a press on the veil runs (cancelling the dialog).
type DismissHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

/// A dialog: a veil over the whole window (or what the caller places it in) that takes every
/// press, and centered on it the panel: the title, a muted message, the content given with
/// `.child(...)`, and its buttons ([`super::DialogButtons`], whose buttons are Tab stops) at the
/// bottom. It fades in with its veil over [`motion::BASE`], without moving, and a dismissed one
/// ([`Self::leaving`]) fades out over [`motion::EXIT`].
///
/// The panel is the caller's for its keys: `.key_context(...)`, `.on_action(...)`,
/// `.track_focus(...)` and the other handlers go on the panel, and `.w(...)` and other styles
/// refine it. With [`Self::focus_scope`] Tab and Shift+Tab go round its controls (call
/// [`bind_keys`] once). Screen readers read it as a dialog (an alert dialog with
/// [`Self::alert`]) named by its title and described by its message.
#[derive(IntoElement)]
#[must_use]
pub struct Dialog {
    title: SharedString,
    alert: bool,
    message: Option<SharedString>,
    width: DialogWidth,
    scope: Option<FocusHandle>,
    panel: Stateful<gpui::Div>,
    children: Vec<AnyElement>,
    buttons: Option<AnyElement>,
    on_dismiss: Option<DismissHandler>,
    viewport: Option<Size<Pixels>>,
    leaving: Option<ElementId>,
    appear: bool,
    veil_id: ElementId,
}

impl Dialog {
    /// A dialog titled `title`. `id` is the panel's element id; the veil's is `"{id}-veil"`.
    pub fn new(id: &str, title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            alert: false,
            message: None,
            width: DialogWidth::default(),
            scope: None,
            panel: div().id(SharedString::from(id.to_owned())),
            children: Vec::new(),
            buttons: None,
            on_dismiss: None,
            viewport: None,
            leaving: None,
            appear: true,
            veil_id: SharedString::from(format!("{id}-veil")).into(),
        }
    }

    /// It asks before something that can't be undone: read as an alert dialog.
    pub fn alert(mut self, alert: bool) -> Self {
        self.alert = alert;
        self
    }

    /// The muted line under the title, which says what it asks; also its description for
    /// screen readers.
    pub fn message(mut self, message: impl Into<SharedString>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// How wide it is (a message's width by default).
    pub fn width(mut self, width: DialogWidth) -> Self {
        self.width = width;
        self
    }

    /// The focus the dialog keeps the keyboard in: the panel tracks it, and Tab and Shift+Tab go
    /// round the controls inside it.
    pub fn focus_scope(mut self, focus: &FocusHandle) -> Self {
        self.scope = Some(focus.clone());
        self.track_focus(focus)
    }

    /// Its buttons, at the bottom: a [`super::DialogButtons`].
    pub fn buttons(mut self, buttons: impl IntoElement) -> Self {
        self.buttons = Some(buttons.into_any_element());
        self
    }

    /// What a press on the veil, outside the panel, runs (usually what Cancel does). Without it,
    /// a press there does nothing (choices made in the dialog are worth keeping).
    pub fn on_dismiss(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Box::new(handler));
        self
    }

    /// The veil's size, for a dialog drawn at the window's corner (`anchored`) rather than over
    /// a parent it fills.
    pub fn viewport(mut self, size: Size<Pixels>) -> Self {
        self.viewport = Some(size);
        self
    }

    /// The dialog was dismissed and is fading out (a [`motion::Leaving`] ghost, `id` its
    /// animation id): its veil lets presses through, and nothing in it can be used.
    pub fn leaving(mut self, id: Option<ElementId>) -> Self {
        self.leaving = id;
        self
    }

    /// Whether it fades in (on by default): off when it comes back at once, so it reads as the
    /// same dialog staying open (a wrong password asked again).
    pub fn appear(mut self, appear: bool) -> Self {
        self.appear = appear;
        self
    }
}

impl InteractiveElement for Dialog {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.panel.interactivity()
    }
}

impl StatefulInteractiveElement for Dialog {}

impl Styled for Dialog {
    fn style(&mut self) -> &mut StyleRefinement {
        self.panel.style()
    }
}

impl ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

/// `buttons` of a dialog that waits for an answer, moving the pointer to its default button as it
/// opens ([`SnapToDefault`]); one fading out (`out`) doesn't. The state lives as long as the
/// dialog is drawn.
fn snapping(buttons: AnyElement, out: bool, window: &mut Window, cx: &mut App) -> AnyElement {
    if out || !cx.has_global::<SnapToDefault>() {
        return buttons;
    }
    let opened = window.use_keyed_state("snap-to-default", cx, |_, _| false);
    div()
        .on_children_prepainted(move |_, window, cx| snap_once(&opened, window, cx))
        .child(buttons)
        .into_any_element()
}

impl RenderOnce for Dialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            title,
            alert,
            message,
            width,
            scope,
            mut panel,
            children,
            buttons,
            on_dismiss,
            viewport,
            leaving,
            appear,
            veil_id,
        } = self;
        let out = leaving.is_some();
        // The caller's styles refine the panel's own.
        let refine = std::mem::take(panel.style());
        let mut panel = panel
            .a11y(
                if alert { Role::AlertDialog } else { Role::Dialog },
                title.clone(),
            )
            .when_some(message.clone(), gpui::StatefulInteractiveElement::aria_description)
            .when_some(scope, |d, scope| {
                let back = scope.clone();
                d.on_action(move |_: &DialogNext, window, cx| {
                    crate::keynav::next_within(&scope, window, cx);
                })
                .on_action(move |_: &DialogPrev, window, cx| {
                    crate::keynav::prev_within(&back, window, cx);
                })
            })
            // A press on the panel isn't one on the veil.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(match width {
                DialogWidth::Message => theme::dialog_w(),
                DialogWidth::Form => theme::dialog_w_wide(),
            })
            .max_w_full()
            .p(theme::dialog_pad())
            .flex()
            .flex_col()
            .gap(theme::dialog_gap())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(theme::type_dialog_title(div().flex_none()).child(title))
            .children(message.map(|message| {
                div()
                    .flex_none()
                    .text_color(theme::text_muted())
                    .child(message)
            }))
            .children(children)
            .children(buttons.map(|buttons| snapping(buttons, out, window, cx)));
        panel.style().refine(&refine);
        let veil = div()
            .id(veil_id)
            .key_context(CONTEXT)
            .map(|d| match viewport {
                Some(size) => d.w(size.width).h(size.height),
                None => d.absolute().inset_0(),
            })
            .p(theme::s_16())
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::veil())
            .map(|d| {
                if out {
                    // Fading out, it lets presses through to what is under it, and its controls
                    // can't be used.
                    d.child(motion::inert(panel))
                } else {
                    // Open, it takes every press, hover and wheel turn, so nothing behind it can
                    // be clicked or changed.
                    d.occlude()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .when_some(on_dismiss, |d, dismiss| {
                            d.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                                // The strip that moves the window, below.
                                let strip = viewport.is_some() && event.position.y < theme::h_bar();
                                (!strip).then(|| dismiss(event, window, cx));
                            })
                        })
                        // Over the whole window, its top still moves the window, so a dialog
                        // partly off the screen can be brought back (#996).
                        .when(viewport.is_some(), |d| d.child(window_drag_strip()))
                        .child(panel.occlude())
                }
            });
        if !motion::enabled() {
            return veil.into_any_element();
        }
        match leaving {
            Some(id) => veil
                .with_animation(id, motion::exit(), |el, t| motion::slide_out(el, t, 0., 0.))
                .into_any_element(),
            None if appear => veil
                .with_animation("dialog-appear", motion::enter(), |el, t| {
                    motion::slide_in(el, t, 0., 0.)
                })
                .into_any_element(),
            None => veil.into_any_element(),
        }
    }
}

/// The title bar's height across the top of a veil over the whole window, moving the window. Its
/// presses must go unhandled, or the system (or `caption_area` off Windows) doesn't start the
/// move: the veil leaves them alone.
fn window_drag_strip() -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(theme::h_bar())
        .caption_area(gpui::WindowControlArea::Drag)
}

/// A line saying what went wrong (a wrong password, a connection that failed): 12 px in the
/// danger color, after an icon in it. Danger text never stands alone: the icon says it is a
/// warning to anyone who doesn't tell the color apart.
pub fn error_line(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .flex()
        .items_start()
        .gap(theme::s_6())
        .text_size(theme::fs_12())
        .text_color(theme::danger())
        .child(
            svg()
                .path(Icon::Info.path())
                .flex_none()
                // Centered on the first line of the text beside it.
                .mt(theme::s_4())
                .size(theme::icon_sm())
                .text_color(theme::danger()),
        )
        .child(div().min_w_0().child(text.into()))
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::components::testing::{Count, aria, click, open, redraw};
    use crate::components::{Button, DialogButtons};

    /// A confirmation as the file list asks one: Cancel and Delete, a press outside cancels.
    fn ask(
        cancels: &Count,
        oks: &Count,
        focus: Option<FocusHandle>,
    ) -> impl Fn() -> AnyElement + 'static {
        let (cancels, oks) = (cancels.clone(), oks.clone());
        move || {
            let (cancel, ok, outside) = (cancels.clone(), oks.clone(), cancels.clone());
            Dialog::new("ask", "Delete permanently?")
                .alert(true)
                .message("a.txt will be deleted. This can't be undone.")
                .map(|d| match &focus {
                    Some(focus) => d.focus_scope(focus),
                    None => d,
                })
                .on_dismiss(move |_, _, _| outside.hit())
                .buttons(
                    DialogButtons::new(
                        Button::new("ask-cancel", "Cancel").on_click(move |_, _, _| cancel.hit()),
                        Button::new("ask-ok", "Delete").on_click(move |_, _, _| ok.hit()),
                    )
                    .danger(true),
                )
                .into_any_element()
        }
    }

    #[gpui::test]
    fn the_buttons_answer_and_a_press_outside_cancels(cx: &mut TestAppContext) {
        let (cancels, oks) = (Count::default(), Count::default());
        let cx = open(cx, ask(&cancels, &oks, None));
        click(cx, "ask-ok");
        assert_eq!((cancels.get(), oks.get()), (0, 1));
        // The window's corner is on the veil, outside the panel.
        cx.simulate_click(
            gpui::point(gpui::px(2.), gpui::px(2.)),
            gpui::Modifiers::none(),
        );
        redraw(cx);
        assert_eq!((cancels.get(), oks.get()), (1, 1));
    }

    #[gpui::test]
    fn screen_readers_read_an_alert_with_its_message(cx: &mut TestAppContext) {
        let (cancels, oks) = (Count::default(), Count::default());
        let cx = open(cx, ask(&cancels, &oks, None));
        let aria = aria(cx, "Delete permanently?");
        assert!(aria.contains("\"role\": \"AlertDialog\""), "{aria}");
        assert!(aria.contains("can't be undone"), "{aria}");
    }

    /// Tab goes from button to button and round, and Space presses the one it is on.
    #[gpui::test]
    fn tab_goes_round_the_buttons(cx: &mut TestAppContext) {
        let (cancels, oks) = (Count::default(), Count::default());
        cx.update(bind_keys);
        let focus = cx.update(|cx| cx.focus_handle());
        let cx: &mut VisualTestContext = open(cx, ask(&cancels, &oks, Some(focus.clone())));
        cx.update(|window, cx| window.focus(&focus, cx));
        redraw(cx);
        let press = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("space");
            let keystroke = gpui::Keystroke::parse("space").unwrap();
            cx.update(|window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                    cx,
                );
            });
            redraw(cx);
        };
        cx.simulate_keystrokes("tab");
        redraw(cx);
        press(cx);
        assert_eq!((cancels.get(), oks.get()), (1, 0), "Tab lands on Cancel");
        cx.simulate_keystrokes("tab");
        redraw(cx);
        press(cx);
        assert_eq!((cancels.get(), oks.get()), (1, 1), "then on Delete");
        cx.simulate_keystrokes("tab");
        redraw(cx);
        press(cx);
        assert_eq!((cancels.get(), oks.get()), (2, 1), "and round to Cancel");
    }

    thread_local! {
        static SETTING_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
        static MOVES: std::cell::RefCell<Vec<(i32, i32)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn setting_on() -> bool {
        SETTING_ON.with(std::cell::Cell::get)
    }

    fn record_move(x: i32, y: i32) {
        MOVES.with(|moves| moves.borrow_mut().push((x, y)));
    }

    /// Opens the confirmation in an active window with the pointer hook installed, as the app does,
    /// once the window is up: what the hook was asked to move the pointer to.
    fn pointer_moves(cx: &mut TestAppContext, setting: bool, install: bool) -> Vec<(i32, i32)> {
        SETTING_ON.with(|on| on.set(setting));
        MOVES.with(|moves| moves.borrow_mut().clear());
        if install {
            cx.update(|cx| {
                set_snap_to_default(
                    cx,
                    SnapToDefault {
                        enabled: setting_on,
                        move_to: record_move,
                    },
                );
            });
        }
        let shown = std::rc::Rc::new(std::cell::Cell::new(false));
        let (cancels, oks) = (Count::default(), Count::default());
        let cx = open(cx, {
            let (shown, ask) = (std::rc::Rc::clone(&shown), ask(&cancels, &oks, None));
            move || {
                if shown.get() {
                    ask()
                } else {
                    div().into_any_element()
                }
            }
        });
        cx.update(|window, _| window.activate_window());
        // The test platform tells the window it is active on a task of its own.
        cx.run_until_parked();
        shown.set(true);
        redraw(cx);
        // Drawing it again, as it is every frame, doesn't move the pointer again.
        redraw(cx);
        let ok = cx.debug_bounds("ask-ok").expect("Delete is drawn");
        let at = cx.update(|window, _| crate::popup::to_screen(window, ok.center()));
        let moves = MOVES.with(|moves| moves.borrow().clone());
        assert!(moves.iter().all(|&to| to == at), "{moves:?} vs {at:?}");
        moves
    }

    /// With the Windows setting on, the pointer goes to the center of the default button once.
    #[gpui::test]
    fn the_pointer_moves_to_the_default_button_when_the_setting_is_on(cx: &mut TestAppContext) {
        assert_eq!(pointer_moves(cx, true, true).len(), 1);
    }

    #[gpui::test]
    fn the_pointer_stays_with_the_setting_off(cx: &mut TestAppContext) {
        assert!(pointer_moves(cx, false, true).is_empty());
    }

    #[gpui::test]
    fn the_pointer_stays_without_the_hook(cx: &mut TestAppContext) {
        assert!(pointer_moves(cx, true, false).is_empty());
    }

    gpui::actions!(dialog_test, [Confirm]);

    /// Enter on a focused Cancel cancels: the dialog's own Enter, its default button, is left
    /// out while one of its buttons has the keyboard.
    #[gpui::test]
    fn enter_presses_the_focused_button(cx: &mut TestAppContext) {
        let (cancels, oks) = (Count::default(), Count::default());
        cx.update(|cx| {
            bind_keys(cx);
            cx.bind_keys([KeyBinding::new("enter", Confirm, Some("Asking"))]);
        });
        let focus = cx.update(|cx| cx.focus_handle());
        let cx: &mut VisualTestContext = open(cx, {
            let (cancels, oks, focus) = (cancels.clone(), oks.clone(), focus.clone());
            move || {
                let (cancel, ok, enter) = (cancels.clone(), oks.clone(), oks.clone());
                Dialog::new("ask", "Delete permanently?")
                    .key_context("Asking")
                    .on_action(move |_: &Confirm, _, _| enter.hit())
                    .focus_scope(&focus)
                    .buttons(DialogButtons::new(
                        Button::new("ask-cancel", "Cancel").on_click(move |_, _, _| cancel.hit()),
                        Button::new("ask-ok", "Delete").on_click(move |_, _, _| ok.hit()),
                    ))
                    .into_any_element()
            }
        });
        cx.update(|window, cx| window.focus(&focus, cx));
        redraw(cx);
        cx.simulate_keystrokes("enter");
        redraw(cx);
        assert_eq!(
            (cancels.get(), oks.get()),
            (0, 1),
            "Enter on the dialog confirms"
        );
        cx.simulate_keystrokes("tab enter");
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        cx.update(|window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                cx,
            );
        });
        redraw(cx);
        assert_eq!(
            (cancels.get(), oks.get()),
            (1, 1),
            "Enter on Cancel cancels"
        );
    }
}
