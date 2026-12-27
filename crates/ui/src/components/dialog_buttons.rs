// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The row of buttons at the bottom of a dialog.

use gpui::{AnyElement, App, StyleRefinement, Window, div, prelude::*};

use super::{Button, ButtonSize, ButtonVariant};
use crate::theme;

/// A dialog's buttons, at its bottom right: Cancel outlined, then OK filled with the accent (or
/// the danger color for a dialog that deletes or removes), both at the dialog size and both Tab
/// stops, with the ring while one has the keyboard.
///
/// Children given with `.child(...)` go at the start of the row, on the left (a link to another
/// way of signing in).
#[derive(IntoElement)]
#[must_use]
pub struct DialogButtons {
    cancel: Button,
    between: Option<Button>,
    ok: Button,
    danger: bool,
    default_cancel: bool,
    leading: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl DialogButtons {
    /// The row with `cancel` and `ok`, made with [`Button::new`] and their handlers; their
    /// variant and size are set here.
    pub fn new(cancel: Button, ok: Button) -> Self {
        Self {
            cancel,
            between: None,
            ok,
            danger: false,
            default_cancel: false,
            leading: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// A third answer, outlined, between Cancel and OK. Where a language's three don't fit side by
    /// side, the last ones go on a line of their own instead of being cut off.
    pub fn between(mut self, button: Button) -> Self {
        self.between = Some(button);
        self
    }

    /// OK deletes or removes: filled in the danger color.
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// Cancel is the default button, which the pointer goes to with Windows' "move the pointer to
    /// the default button" on ([`super::dialog::SnapToDefault`]): for a dialog where OK does what
    /// nobody should do by reflex.
    pub fn default_cancel(mut self, default_cancel: bool) -> Self {
        self.default_cancel = default_cancel;
        self
    }
}

impl Styled for DialogButtons {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for DialogButtons {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.leading.extend(elements);
    }
}

impl RenderOnce for DialogButtons {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            cancel,
            between,
            ok,
            danger,
            default_cancel,
            leading,
            refine,
        } = self;
        let outlined = |button: Button| {
            button
                .variant(ButtonVariant::Standard)
                .size(ButtonSize::Regular)
                .key_stop()
        };
        let three = between.is_some();
        let ok_variant = if danger {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Primary
        };
        // What leads stays on the left; the buttons go to the right either way.
        let spacer = (!leading.is_empty()).then(|| div().flex_1());
        let mut el = div()
            // Enter on a focused button presses that button, not the dialog's default one.
            .key_context(super::dialog::BUTTONS_CONTEXT)
            // Where the default button (OK, the last one, or Cancel, the first) is, for the dialog
            // that moves the pointer to it. Only noted when the app asked for that.
            .on_children_prepainted(move |bounds, _, cx| {
                if cx.has_global::<super::dialog::SnapToDefault>() {
                    let from_end = if default_cancel {
                        1 + usize::from(three)
                    } else {
                        0
                    };
                    let button = bounds.iter().rev().nth(from_end).copied();
                    cx.set_global(super::dialog::DefaultButton(button));
                }
            })
            .pt(theme::s_8())
            .flex()
            .when(three, gpui::Styled::flex_wrap)
            .items_center()
            .justify_end()
            .gap(theme::s_8())
            .children(leading)
            .children(spacer)
            .child(outlined(cancel))
            .children(between.map(outlined))
            .child(ok.variant(ok_variant).size(ButtonSize::Regular).key_stop());
        el.style().refine(&refine);
        el
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::dialog::{DefaultButton, SnapToDefault, set_snap_to_default};
    use crate::components::testing::{Count, click, open};

    /// What the dialog takes for its default button: OK, or Cancel where it was told so.
    #[gpui::test]
    fn cancel_can_be_the_default_button(cx: &mut TestAppContext) {
        cx.update(|cx| {
            set_snap_to_default(
                cx,
                SnapToDefault {
                    enabled: || false,
                    move_to: |_, _| {},
                },
            );
        });
        for (default_cancel, three, id) in [
            (false, false, "ask-ok"),
            (true, false, "ask-cancel"),
            (true, true, "ask-cancel"),
        ] {
            let cx = open(cx, move || {
                DialogButtons::new(
                    Button::new("ask-cancel", "Cancel"),
                    Button::new("ask-ok", "Delete"),
                )
                .when(three, |d| d.between(Button::new("ask-between", "Some")))
                .danger(true)
                .default_cancel(default_cancel)
                .into_any_element()
            });
            let noted = cx.update(|_, cx| cx.global::<DefaultButton>().0);
            let drawn = cx.debug_bounds(id);
            assert!(drawn.is_some(), "{id} is drawn");
            assert_eq!(noted, drawn, "{id}");
        }
    }

    /// Three answers with no room side by side: each is whole, inside the row, and OK comes under
    /// Cancel rather than past the edge.
    #[gpui::test]
    fn three_buttons_wrap_rather_than_being_cut(cx: &mut TestAppContext) {
        let cx = open(cx, || {
            div()
                .debug_selector(|| "row".to_owned())
                .w(gpui::px(240.))
                .child(
                    DialogButtons::new(
                        Button::new("ask-cancel", "Cancel this"),
                        Button::new("ask-ok", "Delete everything"),
                    )
                    .between(Button::new("ask-between", "Delete some of it")),
                )
                .into_any_element()
        });
        let mut bounds = |id: &'static str| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} is drawn"))
        };
        let row = bounds("row");
        let [cancel, between, ok] = ["ask-cancel", "ask-between", "ask-ok"].map(&mut bounds);
        for button in [cancel, between, ok] {
            assert!(
                button.left() >= row.left() && button.right() <= row.right(),
                "{button:?} in {row:?}"
            );
        }
        assert!(ok.top() >= cancel.bottom(), "{ok:?} under {cancel:?}");
        assert!(
            (row.right() - ok.right()).abs() < gpui::px(0.5),
            "still at the right: {ok:?} in {row:?}"
        );
    }

    #[gpui::test]
    fn each_button_runs_its_own_handler(cx: &mut TestAppContext) {
        let (cancels, oks) = (Count::default(), Count::default());
        let cx = open(cx, {
            let (cancels, oks) = (cancels.clone(), oks.clone());
            move || {
                let (cancels, oks) = (cancels.clone(), oks.clone());
                DialogButtons::new(
                    Button::new("ask-cancel", "Cancel").on_click(move |_, _, _| cancels.hit()),
                    Button::new("ask-ok", "Delete").on_click(move |_, _, _| oks.hit()),
                )
                .danger(true)
                .into_any_element()
            }
        });
        click(cx, "ask-ok");
        assert_eq!((cancels.get(), oks.get()), (0, 1));
        click(cx, "ask-cancel");
        assert_eq!((cancels.get(), oks.get()), (1, 1));
    }
}
