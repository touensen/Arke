// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The pane's toasts: the notice ("Copied 3 items", with Undo or another action), progress of
//! file operations and extraction, and errors, stacked in the paper's bottom-right.

use rust_i18n::t;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, KeyBinding, MouseButton, Window, div,
    prelude::*, svg,
};

use super::super::{ErrorAction, Explorer};
use super::Tone;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::op_center::{AdminAsk, AdminPhase, ToastDelays};
use crate::theme;

/// How long regular toasts stay before closing
const NOTICE_TTL: Duration = Duration::from_secs(5);
/// A notice with Undo stays longer, so there's time to reach the button.
const NOTICE_UNDO_TTL: Duration = Duration::from_secs(10);
/// Delay keys of the progress toasts (see [`ToastDelays`]).
const OPS_TOAST: &str = "ops";
const EXTRACT_TOAST: &str = "extract";

/// The width of the toasts in the bottom right corner. A job's time left and speed have a line of
/// their own and its Pause and Cancel sit by the bar, so the longer languages fit in it too.
pub(crate) fn toast_width() -> gpui::Pixels {
    crate::theme::width_for_text(360.)
}

gpui::actions!(
    explorer,
    [
        /// Tab or Right in the error toast: its next button.
        ToastNext,
        /// Shift+Tab or Left in the error toast: its previous button.
        ToastPrev,
        /// Escape in the error toast: back to the list; the toast stays.
        ToastLeave
    ]
);

/// The key context of the error toast while the keyboard is on its buttons.
const TOAST_CONTEXT: &str = "Toast";

pub(in crate::explorer) fn bind_keys(cx: &mut App) {
    let toast = Some(TOAST_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("tab", ToastNext, toast),
        KeyBinding::new("right", ToastNext, toast),
        KeyBinding::new("shift-tab", ToastPrev, toast),
        KeyBinding::new("left", ToastPrev, toast),
        KeyBinding::new("escape", ToastLeave, toast),
    ]);
}

/// The keyboard's way to the error toast (#795): its buttons' focus handles, and whether the
/// error just shown takes the keyboard.
///
/// An operation that fails while the keyboard is in the file list (Delete on a file in use) puts
/// the keyboard on the toast, on Retry (or Sign in) when it offers one and Close otherwise, as
/// File Explorer's "File In Use" dialog takes it; Escape goes back to the list. The keyboard is
/// left alone anywhere else (a text box, a menu, a dialog, another pane), so a failure never
/// interrupts typing, and other errors (a folder that can't be listed) don't take it: F6 reaches
/// any error toast.
pub(crate) struct ErrorKeys {
    details: FocusHandle,
    action: FocusHandle,
    close: FocusHandle,
    /// A failed operation set the error: give it the keyboard when next drawn.
    take: bool,
}

impl ErrorKeys {
    pub(in crate::explorer) fn new(cx: &mut App) -> Self {
        Self {
            details: cx.focus_handle(),
            action: cx.focus_handle(),
            close: cx.focus_handle(),
            take: false,
        }
    }

    /// The error just shown should take the keyboard (see [`ErrorKeys`]).
    pub(in crate::explorer) fn take(&mut self) {
        self.take = true;
    }
}

/// The error toast's buttons for the keyboard: their focus handles in the order drawn, and what
/// a screen reader reads after a button's name (the error).
struct ToastKeys {
    handles: Vec<FocusHandle>,
    about: String,
}

impl Explorer {
    /// Regular toasts close after a while; errors and progress don't.
    ///
    /// The countdown waits while the pointer is on the toast and starts over when it leaves.
    /// A finished (or abandoned) countdown is forgotten, so the same text shown again later (a
    /// second delete: "Moved to Recycle Bin") gets a timer of its own (#887).
    pub(super) fn schedule_notice_dismiss(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.notice.text.clone() else {
            self.notice.toast.timer = None;
            self.notice.toast.hovered = false;
            return;
        };
        if self.notice.toast.hovered {
            self.notice.toast.timer = None;
            return;
        }
        // The same notice still counting down: let it. A notice set again, even with the same
        // words (a second delete within the time: "Moved to Recycle Bin"), is a new string, and
        // counts down from the start, so its Undo gets its whole time (#887).
        let id = Self::notice_id(self.notice.text.as_ref());
        if self
            .notice
            .toast
            .timer
            .as_ref()
            .is_some_and(|(shown_id, _)| *shown_id == id)
        {
            return;
        }
        let shown = notice.clone();
        let ttl = if self
            .notice
            .undo
            .as_ref()
            .is_some_and(|(text, _)| *text == notice)
            || self.notice.actions.iter().any(|a| a.text == notice)
        {
            NOTICE_UNDO_TTL
        } else {
            NOTICE_TTL
        };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ttl).await;
            let _ = this.update(cx, |this, cx| {
                // This task is finished: let go of it without cancelling it from inside.
                if let Some((_, done)) = this.notice.toast.timer.take() {
                    done.detach();
                }
                if this.notice.text.as_deref() == Some(shown.as_str()) {
                    this.notice.text = None;
                    cx.notify();
                }
            });
        });
        self.notice.toast.timer = Some((id, task));
    }

    /// Which notice `text` is: where its string lives. Every notice is set as a new `String`
    /// (`notice.text = Some(..)`), made while the one it replaces still exists, so a notice set
    /// again with the same words is told apart from the one counting down.
    fn notice_id(text: Option<&String>) -> usize {
        text.map_or(0, |text| text.as_ptr() as usize)
    }

    /// Running file operation: current item, progress bar, cancel. Also drawn by other views
    /// that run an operation of their own (the Recycle Bin page).
    pub(crate) fn op_toast<V: 'static>(
        progress: &Arc<crate::shell::OpProgress>,
        verb: &'static str,
        cx: &mut Context<V>,
    ) -> AnyElement {
        use std::sync::atomic::Ordering;
        let done = progress.done.load(Ordering::Relaxed);
        let work = progress.work();
        let cancelling = progress.cancel.load(Ordering::Relaxed);
        let op = t!(verb);
        // If the operation center has this job, use its text (percent, speed, time left) and
        // progress so both match: what is done beside Cancel, and the time left and the speed on
        // a line of their own under it, so neither is cut off in a long language. The second line
        // is there from the start, so the toast doesn't grow when they become known.
        let job = crate::op_center::OpCenter::jobs(cx)
            .iter()
            .find(|job| Arc::ptr_eq(&job.progress, progress))
            .map(|job| {
                let pause = job.can_pause().then(|| job.paused());
                (job.toast_lines(), job.fraction(), pause, job.asks())
            });
        if let Some(((status, pace), fraction, pause, asks)) = job {
            let cancel = Arc::clone(progress);
            return progress_toast(
                "toast-ops",
                crate::op_center::op_icon(verb),
                t!("toast.op_detail", op = op, detail = status).into_owned(),
                pace,
                match (fraction, pause) {
                    _ if asks => Progress::Waiting,
                    (f, Some(true)) => Progress::Paused(f),
                    (Some(f), _) => Progress::Fraction(f),
                    (None, _) => Progress::Indeterminate,
                },
                pause.map(|paused| pause_button(progress, paused, cx)),
                (!cancelling)
                    .then(|| {
                        (
                            t!("toast.cancel"),
                            Box::new(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cancel.request_cancel();
                                cx.notify();
                            })) as Listener,
                        )
                    })
                    .into_iter()
                    .collect(),
            );
        }
        let text = if cancelling {
            t!("toast.op_cancelling", op = op).into_owned()
        } else if done == 0 {
            // Windows is still enumerating the items.
            t!("toast.op_preparing", op = op).into_owned()
        } else {
            t!(
                "toast.op_progress",
                op = op,
                done = arke_core::format::format_count(usize::try_from(done).unwrap_or(usize::MAX))
            )
            .into_owned()
        };
        let bar = if work.total > 0 && done > 0 {
            Progress::Fraction(work.done_clamped() as f32 / work.total as f32)
        } else {
            Progress::Indeterminate
        };
        let cancel = Arc::clone(progress);
        toast(
            "toast-ops",
            crate::op_center::op_icon(verb),
            text,
            Tone::Normal,
            bar,
            (!cancelling)
                .then(|| {
                    (
                        t!("toast.cancel"),
                        Box::new(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cancel.request_cancel();
                            cx.notify();
                        })) as Listener,
                    )
                })
                .into_iter()
                .collect(),
        )
    }

    /// [`Self::op_toast`] that opens the list of file operations when clicked: the jobs waiting
    /// and "Pause queue" are there. The keyboard and screen readers have the list's own button. No
    /// tooltip: it would cover the text.
    fn own_op_toast(
        progress: &Arc<crate::shell::OpProgress>,
        verb: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use std::sync::atomic::Ordering;
        let running = Arc::clone(progress);
        div()
            .id("toast-ops-open")
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                // Its Cancel hears the click first.
                if !running.cancel.load(Ordering::Relaxed) {
                    this.open_ops(cx);
                }
            }))
            .child(Self::op_toast(progress, verb, cx))
            .into_any_element()
    }

    /// Short message with Close, plus Undo when it reports an operation that can still be undone.
    fn notice_toast(&self, notice: &str, cx: &mut Context<Self>) -> AnyElement {
        let mut actions: Vec<(_, Listener)> = Vec::new();
        if let Some((_, id)) = self
            .notice
            .undo
            .as_ref()
            .filter(|(text, id)| text == notice && super::super::UndoHistory::has(cx, *id))
        {
            let id = *id;
            actions.push((
                t!("toast.undo"),
                Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.notice.text = None;
                    this.undo_op(id, cx);
                })),
            ));
        }
        for action in self.notice.actions.iter().filter(|a| a.text == notice) {
            let run = std::rc::Rc::clone(&action.run);
            actions.push((
                std::borrow::Cow::Owned(action.label.to_string()),
                Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.notice.text = None;
                    this.notice.actions.clear();
                    // After this view's update: the action may read it (the sidebar does).
                    let run = std::rc::Rc::clone(&run);
                    cx.defer(move |cx| run(cx));
                    cx.notify();
                })),
            ));
        }
        actions.push((
            t!("toast.close"),
            Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice.text = None;
                cx.notify();
            })),
        ));
        // The countdown to close waits while the pointer is on the toast (see
        // `schedule_notice_dismiss`).
        div()
            .id("toast-notice-hover")
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.notice.toast.hovered != *hovered {
                    this.notice.toast.hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(toast(
                "toast-notice",
                Icon::ArrowRight,
                notice.to_owned(),
                Tone::Normal,
                Progress::None,
                actions,
            ))
            .into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "each toast and its actions, in order"
    )]
    fn render_toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut toasts: Vec<AnyElement> = Vec::new();
        let view = cx.entity_id();
        // Operations of this pane whose card asks to run items as administrator (#586), or waits
        // on the system's prompt after Continue. A compression or extraction that makes what is
        // to be moved then shows as any other.
        let admin: Vec<(u64, AdminAsk, Arc<crate::shell::OpProgress>, &'static str)> =
            crate::op_center::OpCenter::jobs(cx)
                .iter()
                .filter_map(|job| {
                    let ask = job.admin.as_ref()?;
                    (ask.pane == view && ask.phase != AdminPhase::Preparing)
                        .then(|| (job.id, ask.clone(), Arc::clone(&job.progress), job.verb))
                })
                .collect();
        // Progress toasts wait: short jobs are only in the operation center.
        if let Some(job) = self
            .archives.jobs
            // The one running; the others wait in the progress center.
            .first()
            .filter(|job| !admin.iter().any(|(id, ..)| *id == job.job))
            .filter(|_| ToastDelays::shown(cx, view, EXTRACT_TOAST))
        {
            let p = job.progress;
            let progress = if p.total > 0 {
                Progress::Fraction(p.done.min(p.total) as f32 / p.total as f32)
            } else {
                Progress::Indeterminate
            };
            toasts.push(toast(
                "toast-extract",
                Icon::FolderPlus,
                if job.compress {
                    t!("toast.compressing", name = job.name).into_owned()
                } else {
                    t!("toast.extracting", name = job.name).into_owned()
                },
                Tone::Normal,
                progress,
                vec![(
                    t!("toast.cancel"),
                    Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel_extract();
                        cx.notify();
                    })),
                )],
            ));
        }
        if self.running.count() > 0 {
            // A card's own run shows on its card, and a dialog's in the dialog.
            let own_card = self.admin_dialog_waiting()
                || self.running.progress.as_ref().is_some_and(|(progress, _)| {
                    admin.iter().any(|(_, _, p, _)| Arc::ptr_eq(p, progress))
                });
            if !own_card && ToastDelays::shown(cx, view, OPS_TOAST) {
                if let Some((progress, verb)) = &self.running.progress {
                    toasts.push(Self::own_op_toast(progress, verb, cx));
                } else {
                    toasts.push(toast(
                        "toast-ops",
                        Icon::Copy,
                        t!("toast.ops_running").into_owned(),
                        Tone::Normal,
                        Progress::Indeterminate,
                        Vec::new(),
                    ));
                }
            }
        } else if let Some(notice) = &self.notice.text {
            toasts.push(self.notice_toast(notice, cx));
        }
        for (id, ask, progress, verb) in admin {
            // Approved: it runs, with the progress of any operation.
            if ask.phase == AdminPhase::Approving
                && progress.approved.load(std::sync::atomic::Ordering::Relaxed)
            {
                toasts.push(Self::op_toast(&progress, verb, cx));
            } else {
                toasts.push(admin_card(id, &ask, cx));
            }
        }
        if let Some(error) = &self.error {
            let action: Option<(_, Listener)> = self.error_action.as_ref().map(|a| {
                let label = match a {
                    ErrorAction::Retry(_)
                    | ErrorAction::RetryOp(_)
                    | ErrorAction::BrokenDrive(_) => t!("toast.retry"),
                    ErrorAction::Login(_) => t!("toast.login"),
                    ErrorAction::Unlock(_) => t!("toast.unlock"),
                    ErrorAction::OpenDefault(_) => t!("toast.open_default"),
                    ErrorAction::GetAccess { .. } => t!("list.get_access"),
                    ErrorAction::ArchivePassword(_) => t!("archive_password.title"),
                };
                let listener: Listener =
                    Box::new(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.run_error_action(window, cx);
                    }));
                (label, listener)
            });
            // The summary's full list: the names and reasons of every item that failed.
            let failures = self
                .error_failures
                .as_ref()
                .filter(|(text, _)| text == error)
                .map(|(_, list)| list);
            let details: Option<(_, Listener)> = failures.map(|list| {
                let label = if list.open {
                    t!("toast.failures_hide")
                } else {
                    t!("toast.failures_show", count = list.lines.len())
                };
                let listener: Listener = Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some((_, list)) = this.error_failures.as_mut() {
                        list.open = !list.open;
                    }
                    cx.notify();
                }));
                (label, listener)
            });
            if let Some(list) = failures.filter(|list| list.open) {
                toasts.push(failure_list_card(&list.lines));
            }
            // Errors stay until dismissed (or the folder changes), so they can always be closed.
            let close: Listener = Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.error = None;
                this.error_action = None;
                cx.notify();
            }));
            let keys = ToastKeys {
                handles: self.error_buttons(),
                about: error.clone(),
            };
            toasts.push(
                // The keys of the toast's buttons (see `ErrorKeys`).
                div()
                    .key_context(TOAST_CONTEXT)
                    .on_action(cx.listener(|this, _: &ToastNext, window, cx| {
                        this.step_error_toast(true, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ToastPrev, window, cx| {
                        this.step_error_toast(false, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ToastLeave, window, cx| {
                        window.focus(&this.list_focus, cx);
                        cx.notify();
                    }))
                    .child(toast_keyed(
                        "toast-error",
                        Icon::Close,
                        error.clone(),
                        Tone::Danger,
                        Progress::None,
                        details
                            .into_iter()
                            .chain(action)
                            .chain(std::iter::once((t!("toast.close"), close)))
                            .collect(),
                        Some(&keys),
                    ))
                    .into_any_element(),
            );
        }
        if toasts.is_empty() {
            return None;
        }
        Some(
            div()
                .absolute()
                .right(theme::s_16())
                .bottom(theme::s_16())
                .w(toast_width())
                .flex()
                .flex_col()
                .gap(theme::s_8())
                // The toasts take their presses: what is under them (the list, its sideways scroll
                // bar) doesn't hear them. The buttons run first, as the stack's listener is the
                // outermost.
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(toasts)
                .into_any_element(),
        )
    }

    /// The notice toast as drawn now: its text and whether it offers Undo. Only shown while no
    /// operation runs (the progress toast takes its place).
    fn shown_notice(&self, cx: &App) -> Option<(String, bool)> {
        let notice = self
            .notice
            .text
            .as_ref()
            .filter(|_| self.running.count() == 0)?;
        let undo =
            self.notice.undo.as_ref().is_some_and(|(text, id)| {
                text == notice && super::super::UndoHistory::has(cx, *id)
            }) || self.notice.actions.iter().any(|a| &a.text == notice);
        Some((notice.clone(), undo))
    }

    /// A notice that just went away (timed out, closed, replaced by nothing) fades out. Notices are
    /// cleared from many places, so this compares what is shown with the last frame instead.
    pub(super) fn track_notice_exit(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_notice(cx);
        if shown == self.notice.toast.shown {
            return;
        }
        let gone = std::mem::replace(&mut self.notice.toast.shown, shown);
        if self.notice.toast.shown.is_some() {
            self.notice.toast.closing = None;
        } else if let Some(gone) = gone {
            crate::motion::Leaving::start(self, gone, |this| &mut this.notice.toast.closing, cx);
        }
    }

    /// Starts the delay of the progress toasts when a job begins and forgets it when the job ends.
    pub(super) fn track_progress_toasts(&mut self, cx: &mut Context<Self>) {
        ToastDelays::track(cx, OPS_TOAST, self.running.count() > 0);
        ToastDelays::track(cx, EXTRACT_TOAST, !self.archives.jobs.is_empty());
    }

    /// The error toast's buttons as drawn, in order: the list of failed items, the action (Retry,
    /// Sign in...), Close. None while there is no error.
    fn error_buttons(&self) -> Vec<FocusHandle> {
        let Some(error) = &self.error else {
            return Vec::new();
        };
        let keys = &self.error_keys;
        let mut buttons = Vec::with_capacity(3);
        if self
            .error_failures
            .as_ref()
            .is_some_and(|(text, _)| text == error)
        {
            buttons.push(keys.details.clone());
        }
        if self.error_action.is_some() {
            buttons.push(keys.action.clone());
        }
        buttons.push(keys.close.clone());
        buttons
    }

    /// Tab, Shift+Tab and the arrows in the error toast: the next or previous button, round.
    fn step_error_toast(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let buttons = self.error_buttons();
        let count = buttons.len();
        if count == 0 {
            return;
        }
        let next = match buttons.iter().position(|b| b.is_focused(window)) {
            Some(at) if forward => (at + 1) % count,
            Some(at) => (at + count - 1) % count,
            None => 0,
        };
        window.focus(&buttons[next], cx);
        cx.notify();
    }

    /// Puts the keyboard on the error toast: on its action (Retry, Sign in...) when it offers one,
    /// else on Close. False when there is no error.
    pub(crate) fn focus_error_toast(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.error.is_none() {
            return false;
        }
        let keys = &self.error_keys;
        let target = if self.error_action.is_some() {
            keys.action.clone()
        } else {
            keys.close.clone()
        };
        window.focus(&target, cx);
        cx.notify();
        true
    }

    /// Whether the keyboard is on the error toast (F6, `workspace/sidebar_keys.rs`).
    pub(crate) fn error_toast_held(&self, window: &Window) -> bool {
        self.error_buttons().iter().any(|b| b.is_focused(window))
    }

    /// Whether an error toast is up (F6 goes there only then).
    pub(crate) fn error_toast_shown(&self) -> bool {
        self.error.is_some()
    }

    /// Each frame: an operation's failure takes the keyboard from the list (see [`ErrorKeys`]),
    /// and the keyboard left on a button that is gone (the toast closed, Retry ran) goes back to
    /// the list, or to Close while the toast is still up.
    pub(super) fn sync_error_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let take = std::mem::take(&mut self.error_keys.take);
        let keys = &self.error_keys;
        let held = [&keys.details, &keys.action, &keys.close]
            .into_iter()
            .find(|h| h.is_focused(window))
            .cloned();
        if let Some(held) = held {
            if !self.error_buttons().contains(&held) {
                if self.error.is_some() {
                    let close = self.error_keys.close.clone();
                    window.focus(&close, cx);
                } else {
                    window.focus(&self.list_focus, cx);
                }
            }
            return;
        }
        if take && self.error.is_some() && self.list_focus.is_focused(window) {
            self.focus_error_toast(window, cx);
        }
    }

    /// The toasts up now, or else a notice that is fading out.
    pub(crate) fn render_toast_stack(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.render_toasts(cx)
            .or_else(|| self.render_leaving_notice())
    }

    /// The faded-out notice, where it was. Drawn only when no other toast is up, so it never
    /// overlaps one. Its buttons are drawn (inert) so the text wraps, and the buttons sit beside
    /// or below it, as they did.
    fn render_leaving_notice(&self) -> Option<AnyElement> {
        let ghost = self.notice.toast.closing.as_ref()?;
        let (text, undo) = &ghost.value;
        let noop = || -> Listener { Box::new(|_, _, _| {}) };
        let mut actions: Vec<(std::borrow::Cow<'static, str>, Listener)> = Vec::new();
        if *undo {
            actions.push((t!("toast.undo"), noop()));
        }
        actions.push((t!("toast.close"), noop()));
        let toast = toast_body(
            "toast-notice",
            Icon::ArrowRight,
            text.clone(),
            None,
            Tone::Normal,
            Progress::None,
            None,
            actions,
            None,
        );
        Some(
            div()
                .absolute()
                .right(theme::s_16())
                .bottom(theme::s_16())
                .w(toast_width())
                .flex()
                .flex_col()
                .child(crate::motion::leave(
                    div().child(toast),
                    ghost.id("toast-leave"),
                    0.,
                    crate::motion::NUDGE,
                ))
                .into_any_element(),
        )
    }
}

type Listener = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Toast progress bar
#[derive(Clone, Copy)]
enum Progress {
    None,
    /// Waits for the user's answer, with nothing done yet: an empty track
    Waiting,
    /// Unknown remaining time: draw a fixed-length segment
    Indeterminate,
    Fraction(f32),
    /// A paused job: how far it got (if known), in grey, so it reads as standing still.
    Paused(Option<f32>),
}

/// An error toast with Close, for views outside the file list (the Recycle Bin page). The
/// keyboard can be put on Close with `close`, and a screen reader reads the message after its
/// name (#795).
pub(crate) fn error_toast_keyed(
    id: &'static str,
    text: String,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    close: &FocusHandle,
) -> AnyElement {
    let keys = ToastKeys {
        handles: vec![close.clone()],
        about: text.clone(),
    };
    toast_keyed(
        id,
        Icon::Close,
        text,
        Tone::Danger,
        Progress::None,
        vec![(t!("toast.close"), Box::new(on_close) as Listener)],
        Some(&keys),
    )
}

/// An operation's card asking to run items as administrator (#586): what was its progress toast,
/// on the card's own neutral surface (it asks, it isn't an error). The UAC shield, in its own
/// colors; the sentence naming what and where ("Copying to “Program Files” needs administrator
/// permission"); under it, fainter, how many items wait and how many are done (or the item's
/// name, for one) with the answers beside it, the shield on Continue in the accent and Skip when
/// there are several items; Cancel is the card's ✕. After Continue the line says that the system's
/// prompt waits, and after a "no" there that nothing changed. It stays until answered.
fn admin_card(id: u64, ask: &AdminAsk, cx: &mut Context<Explorer>) -> AnyElement {
    use crate::components::{IconButton, IconButtonSize, uac_shield};
    const ID: &str = "toast-admin";
    let sentence = super::super::elevate::card_sentence(ask);
    let status = super::super::elevate::status(ask);
    let asks = ask.asks();
    // A lone item's name gives way to the answers (cut in the middle); counts and messages don't.
    let names_item = ask.phase == AdminPhase::Asking && ask.of <= 1;
    let ix = usize::try_from(id).unwrap_or(0);
    let answers = if asks {
        Some(admin_answers(id, ask.of > 1, cx))
    } else {
        None
    };
    let close = asks.then(|| {
        IconButton::new(("toast-admin-cancel", ix), Icon::Close, t!("toast.cancel"))
            .size(IconButtonSize::Small)
            .quiet()
            .into_div()
            .debug_selector(move || format!("{ID}-cancel"))
            .flex_none()
            // Cancel: the items stay as they are, and the job is the failure it was.
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                crate::op_center::OpCenter::decline_admin(cx, id);
                cx.notify();
            }))
    });
    let body = div()
        .id(("toast-admin", ix))
        .debug_selector(move || ID.to_owned())
        .a11y_live(gpui::Role::Status, format!("{sentence} {status}"))
        .px(theme::s_16())
        .py(theme::s_12())
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_float())
        .flex()
        .gap(theme::s_8())
        .child(div().pt(theme::s_2()).child(uac_shield(theme::icon())))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(theme::s_8())
                        .child(
                            div()
                                .debug_selector(|| format!("{ID}-text"))
                                .flex_1()
                                .min_w_0()
                                .line_clamp(2)
                                .text_ellipsis()
                                .child(sentence),
                        )
                        .children(close),
                )
                .child(
                    // The line under it, with the answers beside it; when the two don't fit side
                    // by side, the answers go under it, at the right.
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(theme::s_8())
                        .gap_y(theme::s_8())
                        .child(
                            div()
                                .debug_selector(|| format!("{ID}-status"))
                                .when(names_item, gpui::Styled::flex_1)
                                .when(!names_item, gpui::Styled::flex_auto)
                                .min_w_0()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_middle()
                                .child(status),
                        )
                        .children(answers),
                ),
        );
    crate::motion::appear(
        div().child(body),
        gpui::ElementId::Name(format!("{ID}-{id}-appear").into()),
        0.,
        crate::motion::NUDGE,
    )
}

/// The card's answers: Continue, with the UAC shield, in the accent; Skip beside it when the card
/// is about several items (`several`), which leaves them as they are.
fn admin_answers(id: u64, several: bool, cx: &mut Context<Explorer>) -> AnyElement {
    use crate::components::{Button, ButtonVariant};
    let ix = usize::try_from(id).unwrap_or(0);
    div()
        .debug_selector(|| "toast-admin-actions".to_owned())
        .ml_auto()
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_8())
        .child(
            Button::new(
                ("toast-admin-continue", ix),
                t!("elevate.continue").into_owned(),
            )
            .variant(ButtonVariant::Primary)
            .uac_shield()
            .selector("toast-admin-continue")
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.continue_admin(id, cx);
            })),
        )
        .when(several, |d| {
            d.child(
                Button::new(("toast-admin-skip", ix), t!("elevate.skip").into_owned())
                    .selector("toast-admin-skip")
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        crate::op_center::OpCenter::decline_admin(cx, id);
                        cx.notify();
                    })),
            )
        })
        .into_any_element()
}

/// A toast that rises in when it first shows up.
fn toast(
    id: &'static str,
    icon: Icon,
    text: String,
    tone: Tone,
    progress: Progress,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
) -> AnyElement {
    toast_keyed(id, icon, text, tone, progress, actions, None)
}

/// [`toast`] whose buttons the keyboard can reach (`keys`, the error toast's).
fn toast_keyed(
    id: &'static str,
    icon: Icon,
    text: String,
    tone: Tone,
    progress: Progress,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
    keys: Option<&ToastKeys>,
) -> AnyElement {
    crate::motion::appear(
        div().child(toast_body(
            id, icon, text, None, tone, progress, None, actions, keys,
        )),
        gpui::ElementId::Name(format!("{id}-appear").into()),
        0.,
        crate::motion::NUDGE,
    )
}

/// Pause (or Resume, while `paused`) on a running operation's toast: a word beside its Cancel,
/// as Cancel is one, so what it does reads without a tooltip. A click pauses or resumes it, and
/// doesn't open the list of operations as a click elsewhere on the toast does.
fn pause_button<V: 'static>(
    progress: &Arc<crate::shell::OpProgress>,
    paused: bool,
    cx: &Context<V>,
) -> AnyElement {
    let label = if paused {
        t!("ops.resume")
    } else {
        t!("ops.pause")
    };
    let progress = Arc::clone(progress);
    crate::components::Button::new(("toast-ops-pause", usize::from(paused)), label.into_owned())
        .variant(crate::components::ButtonVariant::Subtle)
        .selector("toast-ops-pause")
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            crate::op_center::OpCenter::set_paused(cx, &progress, !paused);
            cx.notify();
        }))
        .into_any_element()
}

/// A file operation's progress toast: `text` (the operation and what is done) beside its buttons,
/// and `pace` (the time left and the speed) on a smaller line under it, kept while it is still
/// unknown so the toast keeps its height. `pause`: its Pause button, before the others.
fn progress_toast(
    id: &'static str,
    icon: Icon,
    text: String,
    pace: Option<String>,
    progress: Progress,
    pause: Option<AnyElement>,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
) -> AnyElement {
    // A no-break space holds the line's height.
    let pace = pace.unwrap_or_else(|| "\u{a0}".to_owned());
    crate::motion::appear(
        div().child(toast_body(
            id,
            icon,
            text,
            Some(pace),
            Tone::Normal,
            progress,
            pause,
            actions,
            None,
        )),
        gpui::ElementId::Name(format!("{id}-appear").into()),
        0.,
        crate::motion::NUDGE,
    )
}

/// Every item an error summarized, name and reason each, scrolling when there are many (#575).
fn failure_list_card(lines: &std::sync::Arc<[String]>) -> AnyElement {
    div()
        .id("toast-failures")
        .debug_selector(|| "toast-failures".to_owned())
        .max_h(crate::theme::scaled_px(220.))
        .overflow_y_scroll()
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_float())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .children(lines.iter().map(|line| div().child(line.clone())))
        .into_any_element()
}

/// A toast's card: its icon, `text` and buttons (`lead`, an icon button, before the others),
/// `under` (a line under the text, see [`toast_row`]) and its progress bar.
#[expect(
    clippy::too_many_arguments,
    reason = "a toast's parts, each passed through from its maker"
)]
fn toast_body(
    id: &'static str,
    icon: Icon,
    text: String,
    under: Option<String>,
    tone: Tone,
    progress: Progress,
    lead: Option<AnyElement>,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
    keys: Option<&ToastKeys>,
) -> AnyElement {
    let danger = tone == Tone::Danger;
    let a11y_role = if danger {
        gpui::Role::Alert
    } else {
        gpui::Role::Status
    };
    // Errors read like a WinUI InfoBar (critical): a soft red fill, the message in regular ink
    // and only the icon in the danger color. A red paragraph is hard to read and looks alarming.
    let glyph = if danger {
        // The "i" upside down is an exclamation mark in a circle, the error glyph.
        svg()
            .path(Icon::Info.path())
            .with_transformation(gpui::Transformation::rotate(gpui::radians(
                std::f32::consts::PI,
            )))
            .text_color(theme::danger())
    } else {
        svg().path(icon.path()).text_color(theme::text_muted())
    };
    // Messages are read out when they appear; progress text changes too often for that, so a
    // reader finds it by moving there (the bar below reports the percentage). The line under the
    // text is read after it.
    let spoken = match under.as_deref().map(str::trim) {
        Some(under) if !under.is_empty() => format!("{text}{}{under}", t!("ops.separator")),
        _ => text.clone(),
    };
    let toast = div().id(id);
    let toast = if matches!(progress, Progress::None) {
        toast.a11y_live(a11y_role, spoken)
    } else {
        toast.a11y(a11y_role, spoken)
    };
    toast
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .px(theme::s_16())
        .py(theme::s_12())
        .rounded(theme::r_12())
        .bg(if danger {
            theme::danger_surface()
        } else {
            theme::overlay()
        })
        .shadow(theme::elev_float())
        .map(|toast| {
            let bar = match progress {
                Progress::None => None,
                Progress::Waiting => Some((0., None, false)),
                Progress::Indeterminate => Some((0.3, None, false)),
                Progress::Fraction(f) => Some((f, Some(f), false)),
                Progress::Paused(f) => Some((f.unwrap_or(0.3), f, true)),
            }
            .map(|(fraction, known, paused)| progress_bar(fraction, known, paused));
            // A progress toast's time left and speed have their line to themselves, whole in any
            // language: its buttons (Pause, Cancel) go at the end of the bar's line instead.
            match bar {
                Some(bar) if under.is_some() => toast
                    .child(toast_row(
                        id,
                        glyph.size(theme::icon()).flex_none(),
                        text,
                        under,
                        None,
                        Vec::new(),
                        false,
                        keys,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_12())
                            .child(bar)
                            .children(toast_buttons(id, lead, actions, keys)),
                    ),
                bar => toast
                    .child(toast_row(
                        id,
                        glyph.size(theme::icon()).flex_none(),
                        text,
                        under,
                        lead,
                        actions,
                        // Progress text changes as the job runs: its Cancel stays beside it
                        // rather than jumping between lines whenever the text gets a little
                        // longer or shorter.
                        matches!(progress, Progress::None),
                        keys,
                    ))
                    .children(bar),
            }
        })
        .into_any_element()
}

/// A toast's progress bar: `fraction` of it filled (`known`: the share a screen reader hears),
/// grey while the job is `paused`.
fn progress_bar(fraction: f32, known: Option<f32>, paused: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id("toast-progress")
        .a11y_progress(known)
        .flex_1()
        .min_w_0()
        .h(theme::s_4())
        .rounded(theme::R_FULL)
        .bg(theme::line())
        .overflow_hidden()
        .child(
            div()
                .debug_selector(move || {
                    if paused {
                        "toast-bar-paused"
                    } else {
                        "toast-bar"
                    }
                    .to_owned()
                })
                .h_full()
                .rounded(theme::R_FULL)
                .bg(if paused {
                    theme::text_subtle()
                } else {
                    theme::signal()
                })
                .w(gpui::relative(fraction)),
        )
}

/// A toast's buttons, `lead` (Pause) before the others, at the end of the line they are on.
fn toast_buttons(
    id: &'static str,
    lead: Option<AnyElement>,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
    keys: Option<&ToastKeys>,
) -> Option<gpui::Div> {
    (lead.is_some() || !actions.is_empty()).then(|| {
        div()
            .debug_selector(move || format!("{id}-actions"))
            .ml_auto()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            .children(lead)
            .children(
                actions
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (label, on_click))| {
                        let key = keys.and_then(|k| Some((k.handles.get(ix)?, k.about.as_str())));
                        toast_button(id, ix, label.into_owned(), on_click, key)
                    }),
            )
    })
}

/// Most lines a toast's message takes before it ends in "…". With the buttons out of the way the
/// message has about 300 px, so six lines hold some 250 characters: an error naming a long full
/// path still reads whole, and even a clamped toast stays under 200 px tall.
const TOAST_LINES: usize = 6;

/// A toast's icon and message, then its buttons. Like a WinUI InfoBar, the buttons sit beside a
/// message that fits on one line next to them ("Copied", Close) and, when `wrap` is set and it
/// doesn't, move to a line of their own below it, right-aligned, so the message gets the toast's
/// whole width instead of a narrow column beside them. Without `wrap` (progress) the message stays
/// on one line, ending in "…" when it is too long, so the icon, the text and Cancel stay lined
/// up on its middle (the operation center shows the whole line).
///
/// `under` is a smaller, fainter line below the message, which also stays on one line (a progress
/// toast's time left and speed): with it the message takes the toast's whole width and the
/// buttons sit at the end of that line instead, so the toast is always one line taller.
fn toast_row(
    id: &'static str,
    glyph: impl IntoElement,
    text: String,
    under: Option<String>,
    lead: Option<AnyElement>,
    actions: Vec<(std::borrow::Cow<'static, str>, Listener)>,
    wrap: bool,
    keys: Option<&ToastKeys>,
) -> AnyElement {
    let buttons = toast_buttons(id, lead, actions, keys);
    // Grows from the message's own width (not `flex_1`'s zero basis), so a message too wide to
    // sit beside the buttons pushes them to the next line.
    let lead = div()
        .flex_auto()
        .min_w_0()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(glyph)
        .child({
            let message = div().debug_selector(move || format!("{id}-text")).min_w_0();
            let message = if wrap {
                message.line_clamp(TOAST_LINES).text_ellipsis()
            } else {
                message.truncate()
            };
            message.child(text)
        });
    if let Some(under) = under {
        // The message across the whole toast; below it the fainter line and the buttons.
        return div()
            .flex()
            .flex_col()
            .child(lead)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_x(theme::s_8())
                    .child(
                        // Lined up with the message, past the icon.
                        div()
                            .debug_selector(move || format!("{id}-under"))
                            .flex_auto()
                            .min_w_0()
                            .pl(theme::icon() + theme::s_8())
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(under),
                    )
                    .children(buttons),
            )
            .into_any_element();
    }
    let row = div()
        .flex()
        .items_center()
        .gap_x(theme::s_8())
        .gap_y(theme::s_4());
    let row = if wrap { row.flex_wrap() } else { row };
    row.child(lead).children(buttons).into_any_element()
}

/// One of a toast's buttons: quiet text that lights up on hover. With `key` (its focus handle and
/// the toast's message) the keyboard can be put on it, Space and Enter press it, and a screen
/// reader reads the message after its name. It is no Tab stop of the window: the toast's own keys
/// move between its buttons.
fn toast_button(
    id: &'static str,
    ix: usize,
    label: String,
    on_click: Listener,
    key: Option<(&FocusHandle, &str)>,
) -> AnyElement {
    let button = crate::components::Button::new(("toast-action", ix), label)
        .variant(crate::components::ButtonVariant::Subtle)
        .selector(format!("{id}-action-{ix}"))
        .on_click(on_click);
    match key {
        Some((focus, about)) => button
            .track_focus(focus)
            .into_div()
            .aria_description(about.to_owned())
            .into_any_element(),
        None => button.into_any_element(),
    }
}

/// The pane's notice: its text, what it offers (Undo, another action) and the toast showing it.
/// Operations and the workspace set the text and the offers; the toast is this module's.
pub(crate) struct Notice {
    /// Status bar message, e.g. "Copied 3 items".
    pub(crate) text: Option<String>,
    /// Undo offered on the notice: the notice text it belongs to and the undo id. Ignored once
    /// the notice shows something else.
    pub(crate) undo: Option<(String, u64)>,
    /// Other actions offered on the notice, in order (the sidebar's Undo for a removed favorite;
    /// Retry and "Eject with Windows" for a drive in use): ignored once the notice shows
    /// something else.
    pub(crate) actions: Vec<super::super::NoticeAction>,
    /// The toast's timer and fade.
    pub(crate) toast: NoticeToast,
}

impl Notice {
    pub(in crate::explorer) const fn new() -> Self {
        Self {
            text: None,
            undo: None,
            actions: Vec::new(),
            toast: NoticeToast::new(),
        }
    }
}

/// The notice toast's own state: the timer that closes it, what was drawn last frame and the
/// toast fading out. Only this module changes it; tests read the fading toast.
pub(crate) struct NoticeToast {
    /// The notice counting down to close (`Explorer::notice_id`), and its timer.
    timer: Option<(usize, gpui::Task<()>)>,
    /// The pointer is on the toast: the countdown waits.
    hovered: bool,
    /// The toast drawn last frame (text, offers Undo), to notice it going away.
    shown: Option<(String, bool)>,
    /// A toast that just went away, fading out.
    pub(crate) closing: Option<crate::motion::Leaving<(String, bool)>>,
}

impl NoticeToast {
    pub(super) const fn new() -> Self {
        Self {
            timer: None,
            hovered: false,
            shown: None,
            closing: None,
        }
    }
}
