// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Continue as administrator" for a permanent delete on the Recycle Bin page (#1218, as #586 does
//! for the folders' operations). Some items in the bin are only an administrator's to remove: a
//! folder deleted from another account's bin, such as `SYSTEM`'s `S-1-5-18`, keeps its owner's
//! permissions. File Explorer deletes them after the system's permission prompt; here a card asks
//! first, as the folders' cards do, and nothing asks for permission by itself. Continue deletes
//! those items' `$R` data as administrator (the system's prompt is the only window), then their
//! `$I` records, which are the user's own. Skip leaves them, and the failure is reported as before.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arke_core::failure::FailReason;
use arke_core::path::{key, key_within};
use gpui::{AnyElement, ClickEvent, Context, SharedString, div, prelude::*};
use rust_i18n::t;

use super::{Job, PURGE_VERB, RecycleBin, RecycleEvent, Running};
use crate::a11y::A11yExt as _;
use crate::explorer::spawn_thread;
use crate::op_center::OpCenter;
use crate::shell::{FileOp, ItemFailure, OpOutcome, OpProgress, RecycledItem, SettledOp};
use crate::theme;

/// Where the card stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// Continue deletes the items as administrator.
    Asking,
    /// Continue was pressed: the system's prompt is up, then the items go.
    Approving,
    /// The prompt was answered no: nothing changed, and the card asks again.
    NotApproved,
}

/// Items a permanent delete was refused for lack of permission, waiting for the user's answer.
pub(super) struct AdminAsk {
    pub(super) items: Vec<RecycledItem>,
    pub(super) phase: Phase,
    /// What the failed delete reported, shown again when the card is declined.
    failure: SharedString,
}

/// The items of `asked` the delete was refused with "access denied", the item or something inside
/// it. Failures name where the item was deleted from, as the page shows it.
pub(super) fn refused(asked: &[RecycledItem], failed: &[ItemFailure]) -> Vec<RecycledItem> {
    asked
        .iter()
        .filter(|item| {
            let origin = key(&item.from.join(&item.name));
            failed
                .iter()
                .any(|f| f.reason == FailReason::AccessDenied && key_within(&key(&f.path), &origin))
        })
        .cloned()
        .collect()
}

/// Whether permission is all the delete lacked: every item that failed was refused.
pub(super) fn only_refused(failed: &[ItemFailure]) -> bool {
    failed.iter().all(|f| f.reason == FailReason::AccessDenied)
}

/// The `$I` record beside an item's `$R` data (`$RAB12CD.txt` → `$IAB12CD.txt`).
fn record_of(now: &str) -> Option<PathBuf> {
    let now = Path::new(now);
    let tag = now.file_name()?.to_str()?.strip_prefix("$R")?;
    Some(now.with_file_name(format!("$I{tag}")))
}

impl AdminAsk {
    pub(super) fn new(items: Vec<RecycledItem>, failure: SharedString) -> Self {
        Self {
            items,
            phase: Phase::Asking,
            failure,
        }
    }

    /// "Deleting “x” needs administrator permission", by the item's name in the bin.
    fn sentence(&self) -> String {
        match self.items.as_slice() {
            [one] => t!("elevate.title_delete", name = one.name),
            many => t!(
                "elevate.title_delete_many",
                count = arke_core::format::format_count(many.len())
            ),
        }
        .into_owned()
    }

    fn status(&self) -> String {
        match self.phase {
            Phase::Approving => t!("search.service_busy").into_owned(),
            Phase::NotApproved => t!("elevate.not_approved").into_owned(),
            Phase::Asking => match self.items.as_slice() {
                [one] => one.from.join(&one.name).display().to_string(),
                many => tn!("elevate.items_waiting", many.len()).into_owned(),
            },
        }
    }
}

impl RecycleBin {
    /// A permanent delete ended with `refused` items refused for lack of permission: the card
    /// asks about them, where the system's prompt can help. When permission is all it lacked
    /// (`only`), the card says it all; otherwise the failure is reported beside it too.
    pub(super) fn ask_admin(&mut self, refused: Vec<RecycledItem>, only: bool) {
        let paths: Vec<PathBuf> = refused.iter().map(|i| PathBuf::from(&i.now)).collect();
        if refused.is_empty() || !self.shell.can_elevate(&paths) {
            return;
        }
        let failure = if only {
            self.failure_keys.take = false;
            self.failure.take()
        } else {
            self.failure.clone()
        };
        self.admin = Some(AdminAsk::new(refused, failure.unwrap_or_default()));
    }

    /// Continue on the card: the refused items are deleted as administrator, after the system's
    /// prompt, as a permanent delete of its own (progress and Cancel in the toast, listed in the
    /// operation center).
    pub(super) fn continue_admin(&mut self, cx: &mut Context<Self>) {
        if Self::busy(cx).is_some() {
            return;
        }
        let Some(ask) = self.admin.as_mut().filter(|a| a.phase != Phase::Approving) else {
            return;
        };
        ask.phase = Phase::Approving;
        let items = ask.items.clone();
        let count = items.len();
        let op = SettledOp::plain(FileOp::Delete {
            paths: items.iter().map(|i| PathBuf::from(&i.now)).collect(),
            recycle: false,
        });
        let records: Vec<PathBuf> = items.iter().filter_map(|i| record_of(&i.now)).collect();
        let subject = items.first().map(|item| (item.name.clone(), count));
        let (id, progress) = OpCenter::begin(cx, PURGE_VERB, subject);
        cx.set_global(Running(Some((Job::Purge, Arc::clone(&progress)))));
        cx.notify();
        let shell = Arc::clone(&self.shell);
        let owner = self.owner;
        let worker: Arc<OpProgress> = Arc::clone(&progress);
        let (tx, rx) = flume::bounded(1);
        spawn_thread("recycle-purge-admin", move || {
            let result = shell.file_op_elevated(&op, owner, &worker);
            if matches!(result, Ok(OpOutcome::Done)) {
                // The records are the user's own; one left behind lists nothing.
                for record in &records {
                    let _ = std::fs::remove_file(arke_core::path::verbatim(record));
                }
            }
            let refused = worker.refused.load(Ordering::Relaxed);
            let _ = tx.send((result.map_err(|e| e.to_string()), refused));
        });
        cx.spawn(async move |this, cx| {
            let (result, refused) = rx
                .recv_async()
                .await
                .unwrap_or_else(|_| (Err(t!("ops.crashed").into_owned()), false));
            cx.update(|cx| {
                cx.set_global(Running(None));
                // A "no" at the prompt ran nothing: not a failure of the job.
                let shown = if refused {
                    Ok(OpOutcome::Cancelled)
                } else {
                    result.clone()
                };
                OpCenter::finish(cx, id, PURGE_VERB, &shown);
            });
            let _ = this.update(cx, |this, cx| {
                if refused {
                    if let Some(ask) = this.admin.as_mut() {
                        ask.phase = Phase::NotApproved;
                    }
                    cx.notify();
                    return;
                }
                this.admin = None;
                match result {
                    Ok(OpOutcome::Done) => {
                        this.notice = Some(tn!("recycle.purged", count).into_owned().into());
                    }
                    Ok(OpOutcome::Cancelled) => {
                        this.notice =
                            Some(t!("ops.cancelled", op = t!(PURGE_VERB)).into_owned().into());
                    }
                    Err(why) => {
                        this.failure_keys.take = true;
                        this.failure = Some(
                            t!("ops.failed", op = t!(PURGE_VERB), error = why)
                                .into_owned()
                                .into(),
                        );
                    }
                }
                this.reload(cx);
                cx.emit(RecycleEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    /// Skip (or the card's ✕): the items stay in the bin, and the delete's failure is reported.
    pub(super) fn decline_admin(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.admin.take().filter(|a| a.phase != Phase::Approving) {
            self.failure_keys.take = true;
            self.failure = Some(ask.failure);
        }
        cx.notify();
    }

    /// The card, among the page's toasts: like a folder's operation card (#586), the UAC shield,
    /// the sentence, under it the item (or how many wait) with Continue and Skip beside it.
    pub(super) fn admin_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::components::{Button, ButtonVariant, uac_shield};
        const ID: &str = "recycle-admin";
        let ask = self.admin.as_ref()?;
        let sentence = ask.sentence();
        let status = ask.status();
        let asks = ask.phase != Phase::Approving;
        let answers = asks.then(|| {
            div()
                .ml_auto()
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_8())
                .child(
                    Button::new(
                        "recycle-admin-continue",
                        t!("elevate.continue").into_owned(),
                    )
                    .variant(ButtonVariant::Primary)
                    .uac_shield()
                    .selector("recycle-admin-continue")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.continue_admin(cx);
                    })),
                )
                .child(
                    Button::new("recycle-admin-skip", t!("elevate.skip").into_owned())
                        .selector("recycle-admin-skip")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.decline_admin(cx);
                        })),
                )
        });
        Some(
            div()
                .id(ID)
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
                                .debug_selector(move || format!("{ID}-text"))
                                .line_clamp(2)
                                .text_ellipsis()
                                .child(sentence),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_x(theme::s_8())
                                .gap_y(theme::s_8())
                                .child(
                                    div()
                                        .debug_selector(move || format!("{ID}-status"))
                                        .flex_1()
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
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: &str = r"D:\old\$Recycle.Bin";

    fn item(tag: &str, name: &str) -> RecycledItem {
        RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1-5-21-1\$R{tag}"),
            name: name.to_owned(),
            from: PathBuf::from(FROM),
            deleted: None,
            size: 0,
            is_dir: true,
        }
    }

    fn failure(inside: &str, reason: FailReason) -> ItemFailure {
        ItemFailure::new(PathBuf::from(FROM).join(inside), reason, String::new())
    }

    /// #1218: the items refused, themselves or inside, wait for permission; one that failed for
    /// another reason, or didn't fail, doesn't.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_items_refused_wait_for_permission() {
        let asked = [
            item("AAAAAA", "S-1-5-18"),
            item("BBBBBB", "S-1-5-21-9-1001"),
            item("CCCCCC.txt", "busy.txt"),
            item("DDDDDD.txt", "gone.txt"),
        ];
        let failed = [
            failure("S-1-5-18", FailReason::AccessDenied),
            failure(
                r"s-1-5-21-9-1001\deep\desktop.ini",
                FailReason::AccessDenied,
            ),
            failure("busy.txt", FailReason::InUse),
        ];
        let names: Vec<String> = refused(&asked, &failed)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, ["S-1-5-18", "S-1-5-21-9-1001"]);
        assert!(!only_refused(&failed));
        assert!(only_refused(&failed[..2]));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn an_items_record_is_beside_its_data() {
        assert_eq!(
            record_of(r"C:\$Recycle.Bin\S-1\$RAB12CD.txt"),
            Some(PathBuf::from(r"C:\$Recycle.Bin\S-1\$IAB12CD.txt"))
        );
        assert_eq!(
            record_of(r"C:\$Recycle.Bin\S-1\$RAB12CD"),
            Some(PathBuf::from(r"C:\$Recycle.Bin\S-1\$IAB12CD"))
        );
        assert_eq!(record_of(r"C:\$Recycle.Bin\S-1\other"), None);
    }
}
