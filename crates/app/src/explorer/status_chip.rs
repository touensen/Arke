//! The status row (#528): the folder's item count and, with a selection, how many are selected
//! and their size, in a thin row along the bottom of each pane's paper, like File Explorer's
//! status bar. It used to be in the pane row, where it took room from the path bar.
//!
//! - A row of its own under the list (and the preview pane beside it), so it never covers a row:
//!   the list ends above it. Each pane of a split tab has its own; it doesn't reach the sidebar.
//! - Quiet: small subtle text on the paper itself, starting where the Name column does, nothing
//!   on the right. Only spacing sets it off from the list: a hairline sat right under the list's
//!   sideways scrollbar and looked cramped, in a split pane most of all. It has no background, so
//!   the paper's rounded bottom corners stay as they are.
//! - The size is what the selection's totals already know (`selection_totals.rs`): files, and
//!   folders once their size has been computed; nothing is computed for it. Where the list
//!   doesn't work out folder sizes, it says how many selected folders that leaves out, with
//!   "Calculate size" after it, which works out just those (#991, `asked_sizes.rs`).
//! - With one item selected the row adds when it was modified and created, from the same totals.
//! - A click on the item count shows the folder's own size after it (`status_total.rs`, #775),
//!   another click hides it again.
//! - Settings › Browsing hides it and the list takes the room. Screen readers still find
//!   the counts then, in a status line of no size.

use arke_core::format::{format_count, format_size};
use gpui::{AnyElement, App, ClickEvent, Context, div, prelude::*};
use rust_i18n::t;

use super::Explorer;
use crate::a11y::A11yExt as _;
use crate::theme;

impl Explorer {
    /// What the row says: the folder's or the search's info ("6 items"), and with a selection
    /// "1 selected · 12 B". `None` where no list is shown for it to count (a folder that failed to
    /// open, an empty disc).
    fn status_texts(&self, cx: &App) -> Option<(String, Option<String>)> {
        let blank_disc =
            self.blank_disc.is_some() && self.view().is_none_or(|entries| entries.is_empty());
        if self.failed.is_some() || blank_disc {
            return None;
        }
        // The folder's size follows the count once it was asked for (`status_total.rs`).
        let mut parts = self.info_parts(cx);
        parts.extend(self.status_total_parts());
        let info = parts.join(" · ");
        let selection = self.chip_selection_text();
        (!info.is_empty() || selection.is_some()).then_some((info, selection))
    }

    /// "3 selected · 1.2 MB": the size as far as the selection's totals know it (folders count
    /// once their size is known). In search results only the count, once something is selected
    /// (until then the hit under the cursor only stands in for a selection).
    fn chip_selection_text(&self) -> Option<String> {
        let count = if self.search.mode {
            if !self.search_pick.picked {
                return None;
            }
            self.search_selected_count()
        } else {
            self.selection.len()
        };
        if count == 0 {
            return None;
        }
        let mut text = t!("sel.count", count = format_count(count)).into_owned();
        if let Some(size) = self.selected_size().filter(|_| !self.search.mode) {
            text.push_str(" · ");
            text.push_str(&format_size(size));
            // Folders whose size the list doesn't work out here: how many the total leaves out
            // ("Calculate size" follows, `asked_sizes.rs`).
            if let Some(totals) = self.selection_totals()
                && totals.unsized_dirs > 0
            {
                text.push_str(&tn!("sel.left_out", totals.unsized_dirs));
            }
        }
        if !self.search.mode
            && self
                .selection_totals()
                .is_some_and(|t| t.asked_dirs_computing > 0)
        {
            text.push_str(" · ");
            text.push_str(&t!("props.calculating"));
        }
        // One file or folder: when it was changed and made, as File Explorer's details line has
        // them. Dates come from the totals already taken, formatted once a minute at most.
        if count == 1
            && !self.search.mode
            && let Some(totals) = self.selection_totals()
        {
            let full = crate::prefs::full_dates();
            if let Some((_, modified)) = totals.modified {
                let date = self.date_text(Some(modified), full);
                text.push_str(" · ");
                text.push_str(&t!("sel.modified", date = date.to_string()));
            }
            if let Some(created) = totals.created {
                let date = self.date_text(Some(created), full);
                text.push_str(" · ");
                text.push_str(&t!("sel.created", date = date.to_string()));
            }
        }
        Some(text)
    }

    /// The status row along the bottom of the paper, under the list. Always drawn while the
    /// setting is on and a list is shown, also while it has nothing to say yet, so the list
    /// doesn't change height as a folder loads. With the setting off, only a status line for
    /// screen readers.
    pub(super) fn render_status_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let texts = self.status_texts(cx);
        let spoken = crate::a11y::active()
            .then(|| {
                texts
                    .as_ref()
                    .map(|(info, selection)| join(info, selection.as_deref(), ", "))
            })
            .flatten();
        if !self.display.status_chip {
            let spoken = spoken?;
            return Some(
                div()
                    .id("status-row-a11y")
                    .a11y(gpui::Role::Status, spoken)
                    .absolute()
                    .size_0()
                    .into_any_element(),
            );
        }
        if self.failed.is_some() {
            return None;
        }
        let (info, selection) = texts.unwrap_or_default();
        // A click on the count shows or hides the folder's size; the tooltip says so.
        let toggle = self.status_total_available().then(|| {
            (
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_status_total(cx)),
                if self.status_total_shown() {
                    t!("info.size_hide")
                } else {
                    t!("info.size_show")
                },
            )
        });
        Some(
            div()
                .id("status-row")
                .debug_selector(|| "status-row".to_owned())
                .a11y_lazy(gpui::Role::Status, move || spoken.unwrap_or_default())
                .flex_none()
                .h(theme::s_24())
                .flex()
                .items_center()
                .gap(theme::s_16())
                // Where the Name column starts (the list's inset and the row's padding).
                .pl(theme::list_inset() + super::layout::row_pad_l())
                .pr(theme::s_16())
                .overflow_hidden()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .when(!info.is_empty(), |d| {
                    d.child(
                        div()
                            .id("status-row-count")
                            .debug_selector(|| "status-row-info".to_owned())
                            .min_w_0()
                            .truncate()
                            .when_some(toggle, |d, (on_click, hint)| {
                                d.cursor_pointer()
                                    .on_click(on_click)
                                    .tooltip(crate::workspace::tooltip(hint))
                            })
                            .child(info),
                    )
                })
                .children(selection.map(|selection| {
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(
                            div()
                                .debug_selector(|| "status-row-selection".to_owned())
                                .child(selection),
                        )
                        // Selected folders with no size: worked out on a click (#991).
                        .when(self.offers_selected_sizes(), |d| {
                            d.child(
                                div()
                                    .id("status-row-calculate")
                                    .debug_selector(|| "status-row-calculate".to_owned())
                                    .a11y(gpui::Role::Button, t!("sel.calculate_size"))
                                    .cursor_pointer()
                                    .text_color(theme::text_muted())
                                    .underline()
                                    .hover(|s| s.text_color(theme::text()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.calculate_selected_sizes(cx);
                                    }))
                                    .child(t!("sel.calculate_size")),
                            )
                        })
                }))
                .into_any_element(),
        )
    }

    /// Whether the row offers to work out the selected folders' size (`asked_sizes.rs`).
    fn offers_selected_sizes(&self) -> bool {
        !self.search.mode && self.selection_totals().is_some_and(|t| t.unsized_dirs > 0)
    }

    /// The row's text as a screen reader reads it ("6 items, 1 selected · 12 B"), for the
    /// window's status bar (`workspace/render.rs`), also while the row is hidden.
    pub(crate) fn status_line(&self, cx: &App) -> Option<String> {
        self.status_texts(cx)
            .map(|(info, selection)| join(&info, selection.as_deref(), ", "))
    }
}

/// The info and the selection's text on one line, `sep` between them.
fn join(info: &str, selection: Option<&str>, sep: &str) -> String {
    match selection {
        Some(selection) if !info.is_empty() => format!("{info}{sep}{selection}"),
        Some(selection) => selection.to_owned(),
        None => info.to_owned(),
    }
}
