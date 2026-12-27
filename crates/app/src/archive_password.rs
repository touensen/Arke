// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The password for a protected zip or 7z (#346), asked when extracting it, and when something
//! that is in one is opened, copied out or looked at (#515).
//!
//! The password lives only in this dialog's input and the extraction it starts, or for an archive
//! that is open as a folder in memory ([`arke_core::archive_service`]): never logged, never saved,
//! not copyable. A wrong one brings the dialog back at once (the password is checked before
//! anything is extracted) with that said and the input empty, without the opening motion, so it
//! reads as the same dialog staying open.

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    Subscription, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::net_dialog::{field, label};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(archive_password, [ArchivePasswordCancel]);

const CONTEXT: &str = "ArchivePassword";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "escape",
        ArchivePasswordCancel,
        Some(CONTEXT),
    )]);
}

/// An extraction that stopped for a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PasswordAsk {
    pub(crate) archive: std::path::PathBuf,
    /// Into the folder the archive is in, not a new one.
    pub(crate) here: bool,
    /// The last password didn't open it.
    pub(crate) wrong: bool,
    /// The folder it goes on extracting into, whatever folder the pane shows by then.
    pub(crate) parent: std::path::PathBuf,
    /// As administrator, which the user agreed to.
    pub(crate) as_admin: bool,
}

/// Something in the background that stopped for a password and waits for the answer.
pub(crate) struct PasswordQuestion {
    /// The archive's file name.
    pub(crate) name: String,
    /// The last password didn't open it.
    pub(crate) wrong: bool,
    /// Where the answer goes; `None` for no password.
    pub(crate) reply: flume::Sender<Option<String>>,
    /// Its other end is dropped once nobody waits any more.
    pub(crate) waiting: flume::Receiver<()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ArchivePasswordEvent {
    /// Extract with this password.
    Submit(String),
    /// Cancelled or closed.
    Closed,
}

pub(crate) struct ArchivePasswordDialog {
    /// The archive's file name.
    name: String,
    /// The last password didn't open it.
    wrong: bool,
    /// Fades in: a first ask, not one after a wrong password.
    appear: bool,
    /// Cancelled, and fading out until the window drops it.
    leaving: bool,
    /// What the button does with the password.
    ok: String,
    focus: FocusHandle,
    password: Entity<TextInput>,
    _input: Subscription,
}

impl EventEmitter<ArchivePasswordEvent> for ArchivePasswordDialog {}

impl Focusable for ArchivePasswordDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ArchivePasswordDialog {
    pub(crate) fn new(
        name: String,
        wrong: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let password = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_masked(true, cx);
            input
        });
        let input = cx.subscribe_in(&password, window, Self::on_input);
        window.focus(&password.focus_handle(cx), cx);
        Self {
            name,
            wrong,
            appear: !wrong,
            leaving: false,
            ok: t!("archive_password.ok").into_owned(),
            focus: cx.focus_handle(),
            password,
            _input: input,
        }
    }

    /// Asked for what is in the archive, not to extract all of it.
    #[must_use]
    pub(crate) fn for_opening(mut self) -> Self {
        self.ok = t!("menu.open").into_owned();
        self
    }

    /// Enter extracts and Esc cancels in the input; typing clears "wrong password".
    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.submit(window, cx),
            InputEvent::Cancel => self.cancel(cx),
            InputEvent::Changed => {
                if std::mem::take(&mut self.wrong) {
                    cx.notify();
                }
            }
        }
    }

    /// Extracts with the password. Without one the keyboard goes to the field, so the button isn't
    /// silent to a screen reader.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.password.read(cx).text().to_owned();
        if password.is_empty() {
            window.focus(&self.password.focus_handle(cx), cx);
            return;
        }
        self.password.update(cx, |input, cx| input.set_text("", cx));
        cx.emit(ArchivePasswordEvent::Submit(password));
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        self.password.update(cx, |input, cx| input.set_text("", cx));
        // The window keeps it a moment to fade out (`Workspace::on_archive_password`).
        self.leaving = true;
        cx.emit(ArchivePasswordEvent::Closed);
    }

    /// Whether it fades in. Kept for tests: the motion isn't in what a screen reader reads, and
    /// tests run without animations.
    #[cfg(test)]
    pub(crate) const fn appears_for_test(&self) -> bool {
        self.appear
    }
}

impl Render for ArchivePasswordDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::components::{Button, Dialog, DialogButtons, error_line};
        Dialog::new(
            "archive-password",
            t!("archive_password.title").into_owned(),
        )
        .appear(self.appear)
        .leaving(self.leaving.then(|| "archive-password-leave".into()))
        .key_context(CONTEXT)
        .focus_scope(&self.focus)
        .on_action(cx.listener(|this, _: &ArchivePasswordCancel, _, cx| this.cancel(cx)))
        .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.cancel(cx)))
        .child(
            div()
                .text_color(theme::text_muted())
                .child(t!("archive_password.intro", name = self.name).into_owned()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .child(label(t!("net.password").into_owned()))
                .child(field(&self.password, window, cx)),
        )
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
        .when(self.wrong, |d| {
            let wrong = t!("archive_password.wrong").into_owned();
            // Read out as it appears: a screen reader user isn't left at an empty field.
            d.child(
                error_line(wrong.clone())
                    .id("archive-password-wrong")
                    .a11y_live(gpui::Role::Alert, wrong),
            )
        })
        .buttons(DialogButtons::new(
            Button::new("archive-password-cancel", t!("confirm.cancel").into_owned())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
            Button::new("archive-password-ok", self.ok.clone())
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx))),
        ))
    }
}
