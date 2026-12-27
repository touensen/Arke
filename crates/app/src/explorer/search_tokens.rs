// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The search box's conditions as tokens: the Type, Size and Date terms (`type:image`,
//! `size:>1mb`, `dm:thisweek`, `ext:pdf`...) sit in the box before the text typed, so the box
//! alone says what the pane is searched for, with its scope on the right. The pane row has
//! nothing of its own for it.
//!
//! The query stays one text ([`Explorer::query`]): the tokens, then what is typed in the box.
//! - The panel's filters write their terms as tokens (`filters.rs`); a term typed by hand becomes
//!   one once a space ends it.
//! - × on a token removes it, Backspace at the start of the box removes the last one, Esc clears
//!   the box and its tokens.
//! - A box too narrow for them all shows one token counting them.

use arke_core::index_query as iq;
use gpui::{
    AnyElement, App, ClickEvent, Context, Pixels, SharedString, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Explorer;
use super::top_bar::text_width;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// Room the box keeps for typing beside its tokens before they are counted instead.
fn typing_room() -> Pixels {
    theme::scaled_px(80.)
}

/// Width of one token with `label`: padding, the label, and its ×.
fn token_width(label: &str, window: &Window) -> Pixels {
    let text = text_width(label, theme::fs_12(), gpui::FontWeight::NORMAL, window).ceil();
    theme::s_6() + text + theme::s_2() + theme::s_16() + theme::s_2()
}

impl Explorer {
    /// The query the box holds: its tokens, then the text typed (without an IME composition,
    /// except a Korean syllable, see `TextInput::query_text`).
    pub(super) fn box_query(&self, cx: &App) -> String {
        let typed = self.filter_input.read(cx).query_text();
        iq::join_conditions(&self.filter_terms, &typed)
    }

    /// The box's tokens or its text changed: the query follows, and the filter or search runs
    /// again when it changed.
    fn query_from_box(&mut self, cx: &mut Context<Self>) {
        let query = self.box_query(cx);
        if query != self.query {
            self.query = query;
            self.on_query_changed(cx);
        }
        cx.notify();
    }

    /// A condition typed by hand and ended with a space becomes a token; the one still being
    /// typed (and anything mid composition) stays text.
    pub(super) fn take_typed_conditions(&mut self, cx: &mut Context<Self>) {
        let input = self.filter_input.read(cx);
        let typed = input.committed_text();
        if typed != input.text() {
            return;
        }
        let (terms, rest) = iq::take_conditions(&typed, true);
        if terms.is_empty() {
            return;
        }
        self.filter_terms.extend(terms);
        self.filter_input
            .update(cx, |input, cx| input.replace_text(rest, cx));
    }

    /// Removes token `ix`, or every token (`None`, from the token counting them).
    fn remove_condition(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        match ix {
            Some(ix) if ix < self.filter_terms.len() => {
                self.filter_terms.remove(ix);
            }
            Some(_) => return,
            None => self.filter_terms.clear(),
        }
        self.query_from_box(cx);
    }

    /// Backspace with the caret at the start of the box and nothing selected: the last token
    /// goes. Returns whether it did (otherwise the key is the text box's).
    pub(super) fn backspace_into_tokens(&mut self, cx: &mut Context<Self>) -> bool {
        if self.filter_terms.is_empty() || self.filter_input.read(cx).selection() != (0..0) {
            return false;
        }
        self.filter_terms.pop();
        self.query_from_box(cx);
        true
    }

    /// What the tokens say: each condition's own label, or (`counted`) one saying how many.
    fn token_labels(&self, counted: bool) -> Vec<String> {
        if counted {
            return vec![tn!("filter.conditions", self.filter_terms.len()).into_owned()];
        }
        self.filter_terms
            .iter()
            .map(|term| super::filters::condition_label(term))
            .collect()
    }

    /// Room the tokens take in the box, with the gap after them: each its own, or `counted` as
    /// one.
    pub(super) fn tokens_width(&self, counted: bool, window: &Window) -> Pixels {
        if self.filter_terms.is_empty() {
            return Pixels::ZERO;
        }
        let labels = self.token_labels(counted);
        let gaps = theme::s_4() * (labels.len() - 1) as f32;
        labels.iter().fold(gaps + theme::s_6(), |w, label| {
            w + token_width(label, window)
        })
    }

    /// Whether the box at `width` shows each token, with some room left to type (`chrome`: the
    /// rest of the box, magnifier, × and scope); otherwise one token counts them.
    pub(super) fn tokens_fit(
        &self,
        width: Pixels,
        chrome: Pixels,
        window: &Window,
        cx: &App,
    ) -> bool {
        let text = self.filter_input.read(cx).text();
        let typed = text_width(text, theme::fs_14(), gpui::FontWeight::NORMAL, window);
        chrome + self.tokens_width(false, window) + typed.min(typing_room()) <= width
    }

    /// The tokens in the box (see the module docs); `counted`: one token says how many.
    pub(super) fn render_tokens(
        &self,
        counted: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.filter_terms.is_empty() {
            return None;
        }
        let labels = self.token_labels(counted);
        let all = SharedString::from(self.filter_terms.join(" "));
        let tokens = labels.into_iter().enumerate().map(|(ix, label)| {
            let which = (!counted).then_some(ix);
            let label = SharedString::from(label);
            div()
                .id(("filter-token", ix))
                .debug_selector(move || {
                    if counted {
                        "filter-token-count".to_owned()
                    } else {
                        format!("filter-token-{ix}")
                    }
                })
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_2())
                .h(theme::s_20())
                .pl(theme::s_6())
                .pr(theme::s_2())
                .rounded(theme::r_4())
                .bg(theme::wash_strong())
                .text_size(theme::fs_12())
                .text_color(theme::text())
                .when(counted, |d| d.tooltip_below(all.clone()))
                .child(div().whitespace_nowrap().child(label.clone()))
                .child(
                    div()
                        .id(("filter-token-remove", ix))
                        .debug_selector(move || {
                            if counted {
                                "filter-token-count-remove".to_owned()
                            } else {
                                format!("filter-token-remove-{ix}")
                            }
                        })
                        .a11y_button(t!("filter.remove_named", name = label.to_string()))
                        .size(theme::s_16())
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(theme::r_4())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::wash()))
                        .child(
                            svg()
                                .path(Icon::Close.path())
                                .size(theme::icon_sm())
                                .text_color(theme::text_muted()),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.remove_condition(which, cx);
                        })),
                )
        });
        Some(
            div()
                .debug_selector(|| "filter-tokens".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .children(tokens)
                .into_any_element(),
        )
    }
}
