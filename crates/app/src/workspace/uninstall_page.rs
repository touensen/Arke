// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings > About > "Remove Arke from this PC": a danger button and a confirmation dialog that
//! lists what goes (from `uninstall::plan`, so it matches what runs), with "Keep my settings".
//!
//! Confirming starts `arke --uninstall --wait-pid <this process>` and quits; that process removes
//! everything once this one is gone and shows the summary (`uninstall.rs`).

use gpui::{App, ClickEvent, Context, FocusHandle, KeyBinding, Window, actions, div, prelude::*};
use rust_i18n::t;

use super::settings_panel::{SettingsPanel, card};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, Dialog, DialogButtons, DialogWidth, error_line};
use crate::motion::Leaving;
use crate::theme;
use crate::uninstall::{self, Step};

actions!(workspace, [CancelUninstall]);

const CONTEXT: &str = "UninstallDialog";

pub(super) fn bind_keys(cx: &mut App) {
    // Tab staying in the dialog (#322) is the dialog's own (`components::dialog`).
    cx.bind_keys([KeyBinding::new("escape", CancelUninstall, Some(CONTEXT))]);
}

/// The open confirmation.
pub(super) struct UninstallAsk {
    keep_settings: bool,
    /// Whether the search service is installed; `None` until Windows answered.
    service: Option<bool>,
    /// Starting the removal failed.
    error: Option<String>,
    focus: FocusHandle,
}

/// Settings > About row.
pub(super) fn uninstall_card(cx: &mut Context<SettingsPanel>) -> gpui::AnyElement {
    card(
        Icon::Trash,
        t!("uninstall.title"),
        Some(t!("uninstall.desc")),
        // Outlined in the danger color: destructive, without shouting next to the other cards.
        Button::new("uninstall-open", t!("uninstall.button").into_owned())
            .variant(ButtonVariant::DangerOutline)
            .key_stop()
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.ask_uninstall(window, cx)),
            )
            .into_any_element(),
    )
}

impl SettingsPanel {
    /// Opens the confirmation and asks Windows in the background whether the search service is
    /// installed.
    pub(super) fn ask_uninstall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.uninstall = Some(UninstallAsk {
            keep_settings: false,
            service: None,
            error: None,
            focus,
        });
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("uninstall-service-check", move || {
            let _ = tx.send(arke_indexd::client::installed());
        });
        cx.spawn(async move |this, cx| {
            if let Ok(installed) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(ask) = this.uninstall.as_mut() {
                        ask.service = Some(installed);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Esc, Cancel or a press outside: the confirmation fades out.
    fn cancel_uninstall(
        &mut self,
        _: &CancelUninstall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ask) = self.uninstall.take() {
            window.focus(&self.focus, cx);
            Leaving::start(self, ask, |this| &mut this.uninstall_closing, cx);
            cx.notify();
        }
    }

    fn toggle_keep_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.uninstall.as_mut() {
            ask.keep_settings = !ask.keep_settings;
            cx.notify();
        }
    }

    /// "Remove Arke": hands over to `arke --uninstall` and quits.
    fn confirm_uninstall(&mut self, cx: &mut Context<Self>) {
        let Some(ask) = self.uninstall.as_mut() else {
            return;
        };
        match uninstall::start_from_app(ask.keep_settings) {
            Ok(()) => {
                log::info!("uninstall: handed over, quitting");
                crate::update_quiet::quit(crate::update_quiet::QuitReason::Other, cx);
            }
            Err(err) => {
                ask.error =
                    Some(t!("uninstall.start_failed", error = err.to_string()).into_owned());
                cx.notify();
            }
        }
    }

    /// The confirmation over the settings page (or one cancelled, fading out), or `None` when
    /// closed.
    pub(super) fn render_uninstall_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (ask, leaving) = match (&self.uninstall, &self.uninstall_closing) {
            (Some(ask), _) => (ask, None),
            (None, Some(ghost)) => (&ghost.value, Some(ghost.id("uninstall-leave"))),
            (None, None) => return None,
        };
        let machine = uninstall::Machine::detect(ask.service == Some(true))?;
        let steps = uninstall::plan(&machine, ask.keep_settings);
        let items = steps
            .iter()
            .filter(|s| !matches!(s, Step::QuitArke))
            .map(|step| {
                let kept = matches!(
                    step,
                    Step::KeepSettings(_) | Step::KeepExe(_) | Step::LeaveToSetup
                );
                div()
                    .flex()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex_none()
                            .w(crate::theme::scaled_px(12.))
                            .text_color(theme::text_subtle())
                            .child(if kept { "–" } else { "•" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(kept, |d| d.text_color(theme::text_muted()))
                            .child(uninstall::label(step)),
                    )
            })
            .collect::<Vec<_>>();
        let has_service = steps.contains(&Step::RemoveService);
        let keep = ask.keep_settings;
        let dialog = Dialog::new(
            "uninstall-dialog",
            t!("uninstall.confirm_title").into_owned(),
        )
        .alert(true)
        .width(DialogWidth::Form)
        .message(t!("uninstall.intro").into_owned())
        .leaving(leaving)
        .key_context(CONTEXT)
        .focus_scope(&ask.focus)
        .on_action(cx.listener(Self::cancel_uninstall))
        .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
            this.cancel_uninstall(&CancelUninstall, window, cx);
        }))
        .child(div().flex().flex_col().gap(theme::s_6()).children(items))
        .child(
            div()
                .pt(theme::s_4())
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .child(super::report_page::check_row(
                    "uninstall-keep",
                    t!("uninstall.keep"),
                    keep,
                    {
                        let panel = cx.entity().downgrade();
                        move |cx| {
                            let _ = panel.update(cx, Self::toggle_keep_settings);
                        }
                    },
                ))
                .child(
                    theme::type_caption(div().pl(theme::icon() + theme::s_8()))
                        .child(t!("uninstall.keep_desc").into_owned()),
                ),
        )
        .child(
            theme::type_detail(div())
                .when(has_service, |d| {
                    d.child(div().child(t!("uninstall.uac_note").into_owned()))
                })
                .child(div().child(t!("uninstall.closes_note").into_owned())),
        )
        // Read out as it appears: the keyboard stays on the button.
        .children(ask.error.clone().map(|error| {
            error_line(error.clone())
                .id("uninstall-error")
                .a11y_live(gpui::Role::Alert, error)
        }))
        .buttons(
            DialogButtons::new(
                Button::new("uninstall-cancel", t!("confirm.cancel").into_owned()).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.cancel_uninstall(&CancelUninstall, window, cx);
                    }),
                ),
                Button::new("uninstall-confirm", t!("uninstall.ok").into_owned()).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.confirm_uninstall(cx)),
                ),
            )
            .danger(true),
        );
        Some(dialog.into_any_element())
    }
}
