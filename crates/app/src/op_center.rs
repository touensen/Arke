// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Operation center: file operations (copy, move, delete) tracked in one place, shared by all
//! windows and tabs.
//!
//! The bottom-right toast only says "working" and "just finished"; this keeps the list. Each
//! running job has progress, speed, time left and cancel; finished jobs keep their result (count,
//! duration, failure reasons) for later. Memory only, gone when Arke quits.

use std::collections::VecDeque;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, EntityId, Global, Task};
use rust_i18n::t;

use crate::platform::types::TaskbarProgress;
use crate::shell::{OpOutcome, OpProgress};

/// A running operation gets its bottom-right progress toast only after this long; shorter ones
/// are just in the top bar's operation center.
pub(crate) const TOAST_DELAY: Duration = Duration::from_secs(2);
/// A progress toast that is waiting for [`TOAST_DELAY`], or showing.
struct PendingToast {
    shown: bool,
    /// Reveals the toast and redraws the view; dropped with the job.
    _timer: Task<()>,
}

/// Progress toasts of running jobs, per view and kind. A job that ends before the delay never
/// shows one: short operations are only in the operation center.
#[derive(Default)]
pub(crate) struct ToastDelays(std::collections::HashMap<(EntityId, &'static str), PendingToast>);

impl Global for ToastDelays {}

impl ToastDelays {
    /// Call on every render of `cx`'s view with whether the job `kind` is running: starts the
    /// delay when it begins (the timer redraws the view at the mark, so the toast appears even if
    /// nothing else does) and forgets it when it ends.
    pub(crate) fn track<V: 'static>(cx: &mut Context<V>, kind: &'static str, running: bool) {
        let view = cx.entity_id();
        let waiting = cx
            .try_global::<Self>()
            .is_some_and(|g| g.0.contains_key(&(view, kind)));
        if running == waiting {
            return;
        }
        if !running {
            cx.global_mut::<Self>().0.remove(&(view, kind));
            return;
        }
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_DELAY).await;
            let _ = this.update(cx, |_, cx| {
                let view = cx.entity_id();
                if let Some(toast) = cx.default_global::<Self>().0.get_mut(&(view, kind)) {
                    toast.shown = true;
                }
                cx.notify();
            });
        });
        cx.default_global::<Self>().0.insert(
            (view, kind),
            PendingToast {
                shown: false,
                _timer: timer,
            },
        );
    }

    /// Whether the progress toast of `kind` is due in `view`.
    pub(crate) fn shown(cx: &App, view: EntityId, kind: &'static str) -> bool {
        cx.try_global::<Self>()
            .and_then(|g| g.0.get(&(view, kind)))
            .is_some_and(|toast| toast.shown)
    }
}

/// Finished jobs kept
const HISTORY_MAX: usize = 20;
/// Progress poll interval (redraw, speed)
const TICK: Duration = Duration::from_millis(200);
/// Speed averages over this window
const RATE_WINDOW: Duration = Duration::from_secs(4);
/// A cancelled job not stopped this long after is let go (see [`OpCenter::tick`]): the drive it
/// waits on doesn't answer. Windows stops a job that can stop well within it.
const LET_GO_AFTER: Duration = Duration::from_secs(3);
/// Estimate time left only past this fraction and running time (early estimates jump around)
const ETA_MIN_FRACTION: f64 = 0.03;
/// A job shorter than this ends without a system notification ([`OpCenter::notify_ended`]).
const NOTICE_AFTER: Duration = Duration::from_secs(10);
const ETA_MIN_ELAPSED: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JobState {
    Running,
    Done { took: Duration },
    Cancelled,
    Failed(String),
}

pub(crate) struct Job {
    pub(crate) id: u64,
    /// Operation name (locale key, `op.*`)
    pub(crate) verb: &'static str,
    /// Target: first item's name and total count (unknown for paste until the clipboard is read)
    pub(crate) subject: Option<(String, usize)>,
    pub(crate) progress: Arc<OpProgress>,
    pub(crate) started: Instant,
    pub(crate) state: JobState,
    /// Undo history id once finished, for its "Undo" button (see `explorer_ops::UndoHistory`).
    pub(crate) undo: Option<u64>,
    /// For a finished undo: redo stack id, for its "Redo" button (see `explorer_ops::RedoStack`).
    pub(crate) redo: Option<u64>,
    /// For a failed job: the operation that tries the failed items again ("Retry").
    pub(crate) retry: Option<crate::shell::FileOp>,
    /// Stopped on items only an administrator may change: its card asks to run them so (#586).
    pub(crate) admin: Option<AdminAsk>,
    /// For a job that failed on several items: every one of them, behind the summary (#575).
    pub(crate) failures: Option<crate::shell::FailureList>,
    /// What the user chose about the names taken in its destination, with each conflict as it
    /// was: run again as administrator, it settles the same conflicts the same way instead of
    /// asking again (#586).
    answers: crate::explorer::Answers,
    /// Was waiting in the queue at the last poll; the clock restarts when it starts for real.
    was_queued: bool,
    /// Where the time left is counted from: when it started, or when its work started over
    /// ([`OpProgress::restart`]). `started` keeps the time it took in all.
    pace_from: Instant,
    /// When Cancel was seen while it ran. A job not stopped [`LET_GO_AFTER`] later is let go
    /// ([`OpCenter::tick`]).
    stopping_since: Option<Instant>,
    /// Since when it is paused, as the last poll saw: the time it stays paused counts for neither
    /// the speed nor the time left ([`OpCenter::tick`]).
    paused_at: Option<Instant>,
    /// Recent (time, items done, bytes done) samples for speed
    samples: VecDeque<(Instant, u64, u64)>,
}

/// Where an operation that needs administrator permission stands (#586).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdminPhase {
    /// Its card asks: Continue runs the refused items as administrator.
    Asking,
    /// Continue was pressed on a compression or extraction: it runs as the user, in a folder of
    /// Arke's own, and shows as any other. The system's prompt comes when it is done.
    Preparing,
    /// Continue was pressed: the system's permission prompt is up (or about to be), then the
    /// items run.
    Approving,
    /// The prompt was answered no: the card asks again, saying that nothing changed.
    NotApproved,
}

/// An operation stopped on items only an administrator may change (#586): its card, in the toasts
/// of the pane that ran it and as its row here, asks before the system's prompt shows. The
/// operation's other items are done by then.
#[derive(Clone, Debug)]
pub(crate) struct AdminAsk {
    /// What runs as administrator: the refused items.
    pub(crate) op: crate::shell::FileOp,
    /// The compression or extraction that makes what `op` moves.
    pub(crate) pack: Option<crate::explorer::Pack>,
    /// Where the items of `op` go, when some were refused inside a folder of the operation
    /// (#2698): they run again there, with no name left to settle.
    pub(crate) placed: Option<Box<crate::shell::SettledOp>>,
    /// Items the operation had in all. More than one: the card counts them and offers Skip.
    pub(crate) of: usize,
    /// Items it finished without permission.
    pub(crate) done: usize,
    pub(crate) phase: AdminPhase,
    /// The pane whose toasts show the card.
    pub(crate) pane: EntityId,
    /// The job's failure, which it shows again once the offer is declined or the prompt answered
    /// no.
    failure: String,
}

impl AdminAsk {
    /// Items waiting for permission.
    pub(crate) fn waiting(&self) -> usize {
        item_count(&self.op)
    }

    /// The card asks (rather than waiting on the system's prompt or the items it let run).
    pub(crate) fn asks(&self) -> bool {
        matches!(self.phase, AdminPhase::Asking | AdminPhase::NotApproved)
    }
}

/// What runs after Continue on a card ([`OpCenter::continue_admin`]).
pub(crate) struct AdminRun {
    pub(crate) op: crate::shell::FileOp,
    pub(crate) pack: Option<crate::explorer::Pack>,
    pub(crate) placed: Option<Box<crate::shell::SettledOp>>,
    /// A fresh progress handle for the background thread.
    pub(crate) progress: Arc<OpProgress>,
    /// The user's answers about names taken, from before.
    pub(crate) answers: crate::explorer::Answers,
}

/// How many items `op` acts on.
pub(crate) fn item_count(op: &crate::shell::FileOp) -> usize {
    use crate::shell::FileOp;
    match op {
        FileOp::Copy { sources: paths, .. }
        | FileOp::Move { sources: paths, .. }
        | FileOp::Delete { paths, .. } => paths.len(),
        FileOp::RenameMany { items } => items.len(),
        FileOp::Rename { .. } | FileOp::NewFolder { .. } | FileOp::NewFile { .. } => 1,
    }
}

impl Job {
    pub(crate) fn running(&self) -> bool {
        self.state == JobState::Running
    }

    /// Its card asks to run items as administrator (#586).
    pub(crate) fn asks_admin(&self) -> bool {
        self.admin.as_ref().is_some_and(AdminAsk::asks)
    }

    /// The request its card shows in place of its progress: until the system's prompt is answered
    /// yes, from when it runs like any job.
    pub(crate) fn admin_shown(&self) -> Option<&AdminAsk> {
        let waits = |phase| match phase {
            AdminPhase::Asking | AdminPhase::NotApproved => true,
            AdminPhase::Preparing => false,
            AdminPhase::Approving => !self.progress.approved.load(Ordering::Relaxed),
        };
        self.admin.as_ref().filter(|ask| waits(ask.phase))
    }

    /// Waiting for its turn in the queue (not started yet).
    pub(crate) fn queued(&self) -> bool {
        self.running() && self.progress.queued.load(Ordering::Relaxed)
    }

    /// Paused from its card (and not cancelled since).
    pub(crate) fn paused(&self) -> bool {
        self.running()
            && self.progress.pause.is_on()
            && !self.progress.cancel.load(Ordering::Relaxed)
    }

    /// Whether its card offers Pause (or Resume): it runs, past its turn in the queue, and isn't
    /// stopping or waiting on the user's answer about names taken.
    pub(crate) fn can_pause(&self) -> bool {
        self.running()
            && !self.queued()
            && !self.asks_admin()
            && !self.progress.cancel.load(Ordering::Relaxed)
            && !self.progress.asking.load(Ordering::Relaxed)
    }

    /// Waiting for the user's answer to a question it asked before doing anything: names taken in
    /// its destination, or items that don't fit the Recycle Bin.
    pub(crate) fn asks(&self) -> bool {
        self.running() && self.progress.asking.load(Ordering::Relaxed)
    }

    pub(crate) fn done_items(&self) -> u64 {
        self.progress.done.load(Ordering::Relaxed)
    }

    /// Progress (0-1); `None` until Windows starts reporting. Covers partial progress within one
    /// large file.
    pub(crate) fn fraction(&self) -> Option<f32> {
        self.progress.work().fraction()
    }

    /// All of the work is handed over, and Windows isn't done with it yet: writing out its cache to
    /// a slow drive, or an antivirus reading the new file (#1058).
    fn finishing(&self) -> bool {
        self.running() && self.progress.work().is_complete()
    }

    /// Progress in whole percent; 100 only says that it is over, which a running job isn't.
    pub(crate) fn percent(fraction: f32) -> u32 {
        ((fraction * 100.).floor() as u32).min(99)
    }

    /// It is getting on with its work: past the queue and the questions, and neither paused nor
    /// stopping.
    pub(crate) fn moving(&self) -> bool {
        self.can_pause() && !self.paused() && !self.progress.checking.load(Ordering::Relaxed)
    }

    /// How far it got and the time left, to be read out ([`crate::op_news`]): the percent rather
    /// than the items done, and no speed.
    pub(crate) fn spoken_progress(&self) -> String {
        let done = match self.fraction() {
            Some(f) if !self.finishing() => {
                t!("ops.state_percent", percent = Self::percent(f)).into_owned()
            }
            _ => self.detail_parts().status,
        };
        match self.left_text() {
            Some(left) => format!("{done}{}{left}", t!("ops.separator")),
            None => done,
        }
    }

    /// Bytes done: progress times total size when the total is known (counts a half-copied large
    /// file), else the sum of finished files.
    fn bytes_so_far(&self) -> u64 {
        let total = self.progress.bytes_total.load(Ordering::Relaxed);
        match self.fraction() {
            Some(f) if total > 0 => (f64::from(f) * total as f64) as u64,
            _ => self.progress.bytes.load(Ordering::Relaxed),
        }
    }

    /// Recent items per second.
    pub(crate) fn rate(&self) -> Option<f64> {
        let (first_at, first, _) = *self.samples.front()?;
        let (last_at, last, _) = *self.samples.back()?;
        rate(last.saturating_sub(first), last_at.duration_since(first_at))
    }

    /// Recent bytes per second (copies and cross-drive moves only).
    pub(crate) fn byte_rate(&self) -> Option<f64> {
        let (first_at, _, first) = *self.samples.front()?;
        let (last_at, _, last) = *self.samples.back()?;
        rate(last.saturating_sub(first), last_at.duration_since(first_at))
    }

    /// Speed: "MB/s" when bytes are known (copy, move), like Explorer, else items per second.
    pub(crate) fn speed_text(&self) -> Option<String> {
        if !self.running()
            || self.progress.cancel.load(Ordering::Relaxed)
            || self.progress.pause.is_on()
            || self.progress.queued.load(Ordering::Relaxed)
            || self.progress.verifying.load(Ordering::Relaxed)
            || self.progress.checking.load(Ordering::Relaxed)
            || self.progress.asking.load(Ordering::Relaxed)
        {
            return None;
        }
        if let Some(bytes) = self.byte_rate() {
            let size = arke_core::format::format_size(bytes.round() as u64);
            return Some(t!("ops.rate_bytes", size = size).into_owned());
        }
        self.rate().map(|rate| {
            let per_second = rate.round() as usize;
            tn!("ops.rate", per_second).into_owned()
        })
    }

    /// Estimated time left; none while paused. The time spent paused doesn't count (`pace_from`
    /// moves on by it when the job is resumed).
    pub(crate) fn remaining(&self) -> Option<Duration> {
        if self.paused_at.is_some() || self.progress.pause.is_on() {
            return None;
        }
        remaining(f64::from(self.fraction()?), self.pace_from.elapsed())
    }

    /// Title: what is done to what, as one string (the list draws it from [`Self::title_parts`]).
    #[cfg(test)]
    pub(crate) fn title(&self) -> String {
        self.title_parts().text()
    }

    /// The title cut around the name, so the list can shorten the name alone (see
    /// [`TitleParts`]).
    pub(crate) fn title_parts(&self) -> TitleParts {
        let subject = self
            .subject
            .as_ref()
            .map(|(name, count)| (name.as_str(), *count));
        // Windows asked about items too big for the Recycle Bin, and the user agreed (#1132).
        let for_good = self
            .progress
            .deleted_for_good
            .load(std::sync::atomic::Ordering::Relaxed);
        let verb = match self.verb {
            "op.recycle" if for_good => "op.delete_permanently",
            verb => verb,
        };
        title_parts(verb, subject, &rust_i18n::locale())
    }

    /// Line below the title: progress, speed, time left, or the final result.
    pub(crate) fn detail(&self) -> String {
        let Detail {
            status,
            left,
            speed,
        } = self.detail_parts();
        let parts: Vec<String> = [Some(status), speed, left].into_iter().flatten().collect();
        parts.join(&t!("ops.separator"))
    }

    /// What a system notification says of it once it is done or failed, if it took long enough for
    /// someone to have gone on to something else: a title and a line of text. Whoever cancelled it
    /// knows.
    fn notice(&self) -> Option<(String, String)> {
        let ended = matches!(self.state, JobState::Done { .. } | JobState::Failed(_));
        (ended && self.started.elapsed() >= NOTICE_AFTER)
            .then(|| (self.title_parts().text(), self.detail()))
    }

    /// [`Self::detail`] for the toast, in two lines that each fit its width in every language:
    /// what is done (or the state), and under it the time left and the speed (`None` while
    /// neither is known). One line held all of it and was cut off in Chinese, German, Russian.
    pub(crate) fn toast_lines(&self) -> (String, Option<String>) {
        let Detail {
            status,
            left,
            speed,
        } = self.detail_parts();
        let pace: Vec<String> = left.into_iter().chain(speed).collect();
        let pace = (!pace.is_empty()).then(|| pace.join(&t!("ops.separator")));
        (status, pace)
    }

    /// How much of how much is done: "5.6 GB / 15 GB" while bytes are counted, "3 / 10" for
    /// items; `None` before a total is known.
    fn amount_text(&self) -> Option<String> {
        let work = self.progress.work();
        if work.total == 0 {
            return None;
        }
        let (done, total) = (work.done_clamped(), work.total);
        Some(if work.in_bytes {
            format!(
                "{} / {}",
                arke_core::format::format_size(done),
                arke_core::format::format_size(total)
            )
        } else {
            format!("{done} / {total}")
        })
    }

    /// `done` (the percent or the items so far) with the speed and the time left, as far as they
    /// are known.
    fn pace(&self, done: String) -> Detail {
        Detail {
            status: done,
            left: self.left_text(),
            speed: self.speed_text(),
        }
    }

    /// "about 3 min left", once it can be told.
    fn left_text(&self) -> Option<String> {
        self.remaining()
            .map(|left| t!("ops.eta", time = duration_text(round_eta(left))).into_owned())
    }

    fn detail_parts(&self) -> Detail {
        let items = usize::try_from(self.done_items()).unwrap_or(usize::MAX);
        let status = match &self.state {
            JobState::Running if self.progress.cancel.load(Ordering::Relaxed) => {
                t!("ops.state_stopping").into_owned()
            }
            // Paused: said first, with how far it got (the bar, greyed, shows it too); under it,
            // where the speed was, how much of how much is done.
            JobState::Running if self.paused() => {
                let status = self.fraction().map_or_else(
                    || t!("ops.state_paused").into_owned(),
                    |f| {
                        let percent = t!("ops.state_percent", percent = Self::percent(f));
                        format!("{}{}{percent}", t!("ops.state_paused"), t!("ops.separator"))
                    },
                );
                return Detail {
                    status,
                    left: None,
                    speed: self.amount_text(),
                };
            }
            // Extractions and compressions wait in a queue of their own, which doesn't pause.
            JobState::Running if self.queued() => {
                let paused =
                    crate::op_queue::paused() && !matches!(self.verb, "op.extract" | "op.compress");
                let place = self.progress.queue_place.load(Ordering::Relaxed);
                let total = self.progress.queue_total.load(Ordering::Relaxed);
                // Alone in the line there is no place worth telling.
                if place > 0 && total > 1 {
                    if paused {
                        t!("ops.state_queued_paused_at", place = place, total = total)
                    } else {
                        t!("ops.state_queued_at", place = place, total = total)
                    }
                } else if paused {
                    t!("ops.state_queued_paused")
                } else {
                    t!("ops.state_queued")
                }
                .into_owned()
            }
            // Before a copy or move: reading the destination for names taken there, then waiting
            // for the user's choices about them.
            JobState::Running if self.progress.asking.load(Ordering::Relaxed) => {
                t!("ops.state_asking").into_owned()
            }
            JobState::Running if self.progress.checking.load(Ordering::Relaxed) => {
                t!("ops.state_checking").into_owned()
            }
            JobState::Running if self.progress.verifying.load(Ordering::Relaxed) => {
                self.fraction().map_or_else(
                    || t!("ops.state_verifying").into_owned(),
                    |f| {
                        let percent = Self::percent(f);
                        t!("ops.state_verifying_percent", percent = percent).into_owned()
                    },
                )
            }
            JobState::Running if self.finishing() => t!("ops.state_finishing").into_owned(),
            JobState::Running if self.done_items() == 0 => {
                // One large file: no item finished yet, but there is progress.
                if let Some(f) = self.fraction() {
                    let percent = Self::percent(f);
                    return self.pace(t!("ops.state_percent", percent = percent).into_owned());
                }
                let work = self.progress.work();
                let total = work.total;
                // Bytes coming with no total known before (a virtual machine's tools bringing
                // files over, #678): how much has come, and how fast.
                let received = self.progress.bytes.load(Ordering::Relaxed);
                if received > 0 && total == 0 {
                    let size = arke_core::format::format_size(received);
                    return self.pace(t!("ops.state_received", size = size).into_owned());
                }
                // The copy engine counted the items but reports nothing until one finishes (a big
                // folder going to the Recycle Bin is a single item): say how many. A total of
                // bytes isn't a count (a file dragged out of a zip, before any arrived).
                if total == 0 || work.in_bytes {
                    t!("ops.state_preparing").into_owned()
                } else {
                    tn!(
                        "ops.state_preparing_items",
                        usize::try_from(total).unwrap_or(usize::MAX)
                    )
                    .into_owned()
                }
            }
            JobState::Running => return self.pace(tn!("ops.state_running", items).into_owned()),
            JobState::Done { took } => {
                tn!("ops.state_done", items, time = duration_text(*took)).into_owned()
            }
            JobState::Cancelled => tn!("ops.state_cancelled", items).into_owned(),
            JobState::Failed(why) => t!("ops.state_failed", error = why).into_owned(),
        };
        Detail {
            status,
            left: None,
            speed: None,
        }
    }
}

/// A job's detail in its pieces: what is done (or the state, or the result), and while it runs,
/// the time left and the speed as far as they are known.
struct Detail {
    status: String,
    left: Option<String>,
    speed: Option<String>,
}

/// Stand-ins for the name and the count while a title's template is filled in: private-use
/// characters, which no translation contains, so the text around them can be cut out.
const NAME_MARK: &str = "\u{e000}";
const COUNT_MARK: &str = "\u{e001}";

/// A job title in the pieces the list lays out on one line: when it doesn't fit, the name gives
/// way to "…" first, so the operation and the item count stay readable ("Copy “ClassifiedArch…”
/// and others (4 items)"). The pieces follow the translation, so any word order works.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TitleParts {
    /// Up to the name ("Copy “").
    pub(crate) before: String,
    pub(crate) name: String,
    /// From the name to the count ("” and others ("), or to the end without a count.
    pub(crate) between: String,
    /// The count and what follows it ("4 items)"); empty without a count.
    pub(crate) tail: String,
}

impl TitleParts {
    /// Cuts `filled`, a title template filled in with [`NAME_MARK`] and [`COUNT_MARK`], at the
    /// marks and puts `name` and `count` in their place.
    fn split(filled: &str, name: &str, count: &str) -> Self {
        let Some((before, rest)) = filled.split_once(NAME_MARK) else {
            return Self {
                before: filled.replace(COUNT_MARK, count),
                ..Self::default()
            };
        };
        let (between, tail) = match rest.split_once(COUNT_MARK) {
            Some((between, after)) => (between.to_owned(), format!("{count}{after}")),
            None => (rest.to_owned(), String::new()),
        };
        Self {
            before: before.replace(COUNT_MARK, count),
            name: name.to_owned(),
            between: between.replace(NAME_MARK, name),
            tail: tail.replace(NAME_MARK, name),
        }
    }

    /// The whole title, as one string.
    pub(crate) fn text(&self) -> String {
        [
            self.before.as_str(),
            self.name.as_str(),
            self.between.as_str(),
            self.tail.as_str(),
        ]
        .concat()
    }
}

/// The title of an operation `verb` on `subject` (first item's name and how many items) in
/// `locale`.
fn title_parts(verb: &str, subject: Option<(&str, usize)>, locale: &str) -> TitleParts {
    let Some((name, count)) = subject else {
        return TitleParts {
            before: t!(verb, locale = locale).into_owned(),
            ..TitleParts::default()
        };
    };
    // "Move ... to Recycle Bin" wraps the name, so it doesn't fit the "<op> <name>" pattern.
    let filled = match (verb, count) {
        ("op.recycle", 1) => t!("ops.recycle_one", locale = locale, name = NAME_MARK),
        ("op.recycle", _) => t!(
            "ops.recycle_many",
            locale = locale,
            name = NAME_MARK,
            count = COUNT_MARK
        ),
        (_, 1) => t!(
            "ops.subject_one",
            locale = locale,
            op = t!(verb, locale = locale),
            name = NAME_MARK
        ),
        _ => t!(
            "ops.subject_many",
            locale = locale,
            op = t!(verb, locale = locale),
            name = NAME_MARK,
            count = COUNT_MARK
        ),
    };
    TitleParts::split(&filled, name, &arke_core::format::format_count(count))
}

/// Items per second; `None` when too short (fewer than two samples) or nothing moved.
fn rate(items: u64, over: Duration) -> Option<f64> {
    (over >= Duration::from_secs(1) && items > 0).then(|| items as f64 / over.as_secs_f64())
}

/// Time left at the current speed, given `fraction` done in `elapsed`.
fn remaining(fraction: f64, elapsed: Duration) -> Option<Duration> {
    if fraction < ETA_MIN_FRACTION || fraction >= 1. || elapsed < ETA_MIN_ELAPSED {
        return None;
    }
    Some(elapsed.mul_f64((1. - fraction) / fraction))
}

/// Round time left: to 5 seconds under a minute, to minutes beyond.
fn round_eta(left: Duration) -> Duration {
    let secs = left.as_secs();
    Duration::from_secs(if secs < 60 {
        secs.div_ceil(5).max(1) * 5
    } else {
        secs.div_ceil(60) * 60
    })
}

/// "42 s", "3 min 5 s", "2 h 10 min".
/// The icon of a file operation, by its verb: the same in the operation center and the toast at
/// the bottom (a move shows scissors, as Cut does).
pub(crate) fn op_icon(verb: &str) -> crate::assets::Icon {
    use crate::assets::Icon;
    match verb {
        "op.recycle" | "op.delete_permanently" => Icon::Trash,
        "op.move" => Icon::Cut,
        _ => Icon::Copy,
    }
}

pub(crate) fn duration_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        t!("ops.seconds", s = secs.max(1)).into_owned()
    } else if secs < 3600 {
        let (m, s) = (secs / 60, secs % 60);
        if s == 0 {
            t!("ops.minutes", m = m).into_owned()
        } else {
            t!("ops.minutes_seconds", m = m, s = s).into_owned()
        }
    } else {
        t!("ops.hours_minutes", h = secs / 3600, m = secs % 3600 / 60).into_owned()
    }
}

#[derive(Default)]
pub(crate) struct OpCenter {
    /// Newest last
    jobs: Vec<Job>,
    next_id: u64,
    /// The periodic progress task is running
    ticking: bool,
    /// Something finished while the list was closed: mark the button (`true` if anything failed)
    unseen: Option<bool>,
    /// What the windows' taskbar buttons were last told (#895): sent again only when it changes.
    taskbar: TaskbarProgress,
    /// What a screen reader is told of the jobs.
    news: crate::op_news::OpNews,
    /// Long jobs that just ended, for a system notification: a title and a line of text.
    ended: Vec<(String, String)>,
    /// Tests: the notifications asked for.
    #[cfg(test)]
    notified: Vec<(String, String)>,
}

impl Global for OpCenter {}

impl OpCenter {
    /// Start a job: returns its id and the progress handle for the background thread.
    pub(crate) fn begin(
        cx: &mut App,
        verb: &'static str,
        subject: Option<(String, usize)>,
    ) -> (u64, Arc<OpProgress>) {
        let progress = Arc::new(OpProgress::default());
        let id = Self::begin_with(cx, verb, subject, Arc::clone(&progress));
        (id, progress)
    }

    /// A screen reader is told how job `id` ended, however short it was.
    pub(crate) fn tell_end(cx: &mut App, id: u64) {
        if cx.has_global::<Self>() {
            cx.update_global::<Self, _>(|center, _| center.news.expect(id));
        }
    }

    /// [`Self::begin`] for a job that runs already, with its progress.
    pub(crate) fn begin_with(
        cx: &mut App,
        verb: &'static str,
        subject: Option<(String, usize)>,
        progress: Arc<OpProgress>,
    ) -> u64 {
        let center = cx.default_global::<Self>();
        center.next_id += 1;
        let id = center.next_id;
        center.jobs.push(Job {
            id,
            verb,
            subject,
            progress,
            started: Instant::now(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        });
        log::info!("op {id} ({verb}): started");
        // Notify views watching this global that a job was added.
        cx.update_global::<Self, _>(|_, _| {});
        Self::keep_ticking(cx);
        id
    }

    /// Starts the periodic progress task unless it runs already (a job just started).
    fn keep_ticking(cx: &mut App) {
        let center = cx.default_global::<Self>();
        if std::mem::replace(&mut center.ticking, true) {
            return;
        }
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let more = cx.update(|cx| {
                    let more = cx.update_global::<Self, _>(|center, _| center.tick());
                    Self::show_on_taskbar(cx);
                    Self::notify_ended(cx);
                    more
                });
                if !more {
                    break;
                }
            }
        })
        .detach();
    }

    /// What the running jobs add up to on a taskbar button: a share of all their work once Windows
    /// reports it, a marquee before, yellow while a card waits for the user's answer about
    /// permission or a job is paused, nothing when none runs. Never 100 while one runs, as the
    /// list says.
    fn taskbar_progress(&self) -> TaskbarProgress {
        let (mut running, mut waiting) = (false, false);
        let (mut total, mut done) = (0u64, 0u64);
        for job in self.jobs.iter().filter(|job| job.running()) {
            running = true;
            waiting |= job.asks_admin() || job.paused();
            let work = job.progress.work();
            total += work.total;
            done += work.done_clamped();
        }
        if !running {
            return TaskbarProgress::Off;
        }
        if total == 0 || done == 0 {
            return if waiting {
                TaskbarProgress::Paused(0)
            } else {
                TaskbarProgress::Indeterminate
            };
        }
        let share = u8::try_from((done.saturating_mul(100) / total).min(99)).unwrap_or(99);
        if waiting {
            TaskbarProgress::Paused(share)
        } else {
            TaskbarProgress::Percent(share)
        }
    }

    /// Shows the jobs' progress on the taskbar buttons of Arke's windows (#895). Called on each
    /// tick, but a button is told only when what it shows changes (a whole percent at most, so a
    /// few times a second), and the platform layer makes the call off the UI thread.
    fn show_on_taskbar(cx: &mut App) {
        let Some(wanted) = cx.try_global::<Self>().map(Self::taskbar_progress) else {
            return;
        };
        let changed = cx.update_global::<Self, _>(|center, _| {
            std::mem::replace(&mut center.taskbar, wanted) != wanted
        });
        if !changed {
            return;
        }
        for handle in cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<crate::workspace::Workspace>())
        {
            if let Ok(Some(window)) =
                handle.update(cx, |_, window, _| crate::shell::window_ref(window))
            {
                crate::platform::sys::set_taskbar_progress(window, wanted);
            }
        }
    }

    /// Long jobs that just ended get a notification of the system's when no window of Arke is in
    /// front: whoever waits for them is in another program, where neither the list nor what a
    /// screen reader is told ([`crate::op_news`]) reaches them.
    fn notify_ended(cx: &mut App) {
        if cx
            .try_global::<Self>()
            .is_none_or(|center| center.ended.is_empty())
        {
            return;
        }
        // Tests have no window on the desktop to be in front.
        let in_front = cfg!(test) || crate::platform::sys::owns_foreground();
        let away = cx.active_window().is_none() || !in_front;
        cx.update_global::<Self, _>(|center, _| {
            for (title, text) in std::mem::take(&mut center.ended) {
                if away {
                    crate::platform::tray::notify(&title, &text);
                    #[cfg(test)]
                    center.notified.push((title, text));
                }
            }
        });
    }

    /// Tests: the notifications asked for, a title and a line of text each.
    #[cfg(test)]
    pub(crate) fn notified_for_test(cx: &App) -> Vec<(String, String)> {
        cx.try_global::<Self>()
            .map_or_default(|center| center.notified.clone())
    }

    /// Job done (or canceled, failed). `verb` may be more specific than at start (paste turns out
    /// to be copy or move). A failure is kept as its display text for the list.
    pub(crate) fn finish<E: std::fmt::Display>(
        cx: &mut App,
        id: u64,
        verb: &'static str,
        result: &Result<OpOutcome, E>,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) else {
                return;
            };
            let outcome = match result {
                Ok(OpOutcome::Done) => "done",
                Ok(OpOutcome::Cancelled) => "cancelled",
                Err(_) => "failed",
            };
            // Timed from the click when the cancel came through it, else from when the periodic
            // tick first saw it.
            let after_cancel = job
                .progress
                .cancelled_at()
                .or(job.stopping_since)
                .map_or_else(String::new, |since| {
                    format!(", {:?} after cancel", since.elapsed())
                });
            // What the operation did, from the platform layer: one line, for the copies, moves and
            // deletes that leave one (`arke_platform::op_summary`).
            let summary = job.progress.log.take_line();
            // Let go while stuck (`tick`): it stays cancelled, as its card has said since.
            if !job.running() && job.stopping_since.is_some() {
                log::info!(
                    "op {id} ({verb}): let go before, came back at last: {outcome}{after_cancel}"
                );
                if let Some(summary) = summary {
                    log::info!("op {id} ({verb}): {summary}");
                }
                return;
            }
            log::info!(
                "op {id} ({verb}): {outcome} in {:?}{after_cancel}",
                job.started.elapsed()
            );
            if let Some(summary) = summary {
                log::info!("op {id} ({verb}): {summary}");
            }
            job.verb = verb;
            // Run as administrator: the card is answered, whatever came of it.
            if !job.asks_admin() {
                job.admin = None;
            }
            // However the producer counted, an operation that ended well is all done: a producer
            // that under-reports can't leave its bar short.
            if matches!(result, Ok(OpOutcome::Done)) {
                job.progress.finish_work();
            }
            job.state = match result {
                Ok(OpOutcome::Done) => JobState::Done {
                    took: job.started.elapsed(),
                },
                Ok(OpOutcome::Cancelled) => JobState::Cancelled,
                Err(why) => JobState::Failed(why.to_string()),
            };
            center.news.finished(job, Instant::now());
            center.ended.extend(job.notice());
            let failed = matches!(job.state, JobState::Failed(_));
            center.unseen = Some(center.unseen.unwrap_or(false) || failed);
            center.trim();
        });
        Self::notify_ended(cx);
    }

    /// Drops a job that stopped only to ask something (an archive's password, #346): the retry
    /// is a job of its own.
    pub(crate) fn forget(cx: &mut App, id: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| center.jobs.retain(|job| job.id != id));
    }

    /// The finished job can be undone with this undo history id.
    pub(crate) fn set_undo(cx: &mut App, id: u64, undo: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                job.undo = Some(undo);
            }
        });
    }

    /// The finished undo can be redone with this redo stack id.
    pub(crate) fn set_redo(cx: &mut App, id: u64, redo: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                job.redo = Some(redo);
            }
        });
    }

    /// The failed job can be retried with this operation.
    pub(crate) fn set_retry(cx: &mut App, id: u64, op: crate::shell::FileOp) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                job.retry = Some(op);
            }
        });
    }

    /// The failed job stopped on items only an administrator may change (#586): its card asks to
    /// run `op` (those items, where `placed` has them, or what `pack` makes) so, in `pane`'s toasts
    /// and as its row here. `done`: the items it finished.
    pub(crate) fn ask_admin(
        cx: &mut App,
        id: u64,
        op: crate::shell::FileOp,
        pack: Option<crate::explorer::Pack>,
        placed: Option<Box<crate::shell::SettledOp>>,
        done: usize,
        pane: EntityId,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                let JobState::Failed(failure) = &job.state else {
                    return;
                };
                job.admin = Some(AdminAsk {
                    of: job.subject.as_ref().map_or(1, |(_, count)| *count),
                    op,
                    pack,
                    placed,
                    done,
                    phase: AdminPhase::Asking,
                    pane,
                    failure: failure.clone(),
                });
            }
        });
    }

    /// The new job `id` goes on with a compression or extraction whose card was answered: it makes
    /// what `op` moves as administrator.
    pub(crate) fn prepare_admin(
        cx: &mut App,
        id: u64,
        op: crate::shell::FileOp,
        pack: crate::explorer::Pack,
        pane: EntityId,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                job.admin = Some(AdminAsk {
                    op,
                    pack: Some(pack),
                    placed: None,
                    of: 1,
                    done: 0,
                    phase: AdminPhase::Preparing,
                    pane,
                    failure: std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string(),
                });
            }
        });
    }

    /// The compression or extraction `id` made what is to be moved: the system's prompt is next.
    pub(crate) fn placing(cx: &mut App, id: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id)
                && let Some(admin) = job.admin.as_mut()
            {
                admin.phase = AdminPhase::Approving;
            }
        });
    }

    /// Continue on the job's card: it runs again, on the items waiting for permission. `None`
    /// unless the card asks.
    pub(crate) fn continue_admin(cx: &mut App, id: u64) -> Option<AdminRun> {
        if !cx.has_global::<Self>() {
            return None;
        }
        let started = cx.update_global::<Self, _>(|center, _| {
            let job = center.jobs.iter_mut().find(|job| job.id == id)?;
            let admin = job.admin.as_mut().filter(|a| a.asks())?;
            admin.phase = if admin.pack.is_some() {
                AdminPhase::Preparing
            } else {
                AdminPhase::Approving
            };
            let (op, pack) = (admin.op.clone(), admin.pack.clone());
            let placed = admin.placed.clone();
            let progress = Arc::new(OpProgress::default());
            job.progress = Arc::clone(&progress);
            job.state = JobState::Running;
            job.started = Instant::now();
            job.pace_from = job.started;
            job.samples.clear();
            job.was_queued = false;
            job.stopping_since = None;
            job.paused_at = None;
            Some(AdminRun {
                op,
                pack,
                placed,
                progress,
                answers: job.answers.clone(),
            })
        });
        if started.is_some() {
            Self::keep_ticking(cx);
        }
        started
    }

    /// The user answered the job's question about names taken in its destination: kept, so
    /// running it again as administrator doesn't ask again about the same names.
    pub(crate) fn remember_answers(
        cx: &mut App,
        progress: &Arc<OpProgress>,
        answers: crate::explorer::Answers,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center
                .jobs
                .iter_mut()
                .find(|job| Arc::ptr_eq(&job.progress, progress))
            {
                job.answers.extend(answers);
            }
        });
    }

    /// The system's permission prompt was answered no: nothing ran, and the card asks again.
    pub(crate) fn admin_refused(cx: &mut App, id: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id)
                && let Some(admin) = job.admin.as_mut()
            {
                admin.phase = AdminPhase::NotApproved;
                job.state = JobState::Failed(admin.failure.clone());
            }
        });
    }

    /// Skip or Cancel on the job's card: the items waiting for permission stay as they are, and
    /// the job is the failure it was.
    pub(crate) fn decline_admin(cx: &mut App, id: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id)
                && job.asks_admin()
            {
                job.admin = None;
            }
        });
    }

    /// Pause or Resume on the card of the job with `progress` (its row here, or its toast): see
    /// [`crate::op_queue::pause_job`].
    pub(crate) fn set_paused(cx: &mut App, progress: &Arc<OpProgress>, paused: bool) {
        let job = Self::jobs(cx)
            .iter()
            .find(|job| Arc::ptr_eq(&job.progress, progress))
            .filter(|job| job.can_pause())
            .map(|job| (job.id, job.verb));
        let Some((id, verb)) = job else {
            return;
        };
        log::info!(
            "op {id} ({verb}): {}",
            if paused { "paused" } else { "resumed" }
        );
        crate::op_queue::pause_job(progress, paused);
        // Redraws the views showing it.
        cx.update_global::<Self, _>(|_, _| {});
    }

    /// Resumes every paused job: with no window left, nobody could (a quit waiting for them).
    pub(crate) fn resume_all(cx: &App) {
        for job in Self::jobs(cx).iter().filter(|job| job.paused()) {
            log::info!("op {} ({}): resumed, no window is left", job.id, job.verb);
            crate::op_queue::pause_job(&job.progress, false);
        }
    }

    /// A job's card asks to run items as administrator: the top bar's button shows a dot.
    pub(crate) fn asking_admin(cx: &App) -> bool {
        Self::jobs(cx).iter().any(Job::asks_admin)
    }

    /// Takes the job's retry operation (once: the retry runs as a new job).
    pub(crate) fn take_retry(cx: &mut App, id: u64) -> Option<crate::shell::FileOp> {
        if !cx.has_global::<Self>() {
            return None;
        }
        cx.update_global::<Self, _>(|center, _| {
            center
                .jobs
                .iter_mut()
                .find(|job| job.id == id)
                .and_then(|job| job.retry.take())
        })
    }

    /// What has run job `id`'s operation so far ("fast copy", "copy engine"...), for the log.
    pub(crate) fn ran(cx: &App, id: u64) -> Vec<&'static str> {
        cx.try_global::<Self>()
            .and_then(|center| center.jobs.iter().find(|job| job.id == id))
            .map_or_default(|job| job.progress.log.paths())
    }

    /// The failed job has this list of every failed item behind its summary.
    pub(crate) fn set_failures(cx: &mut App, id: u64, list: crate::shell::FailureList) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                job.failures = Some(list);
            }
        });
    }

    /// Opens or closes the full list of a failed job's items.
    pub(crate) fn toggle_failures(cx: &mut App, id: u64) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(list) = center
                .jobs
                .iter_mut()
                .find(|job| job.id == id)
                .and_then(|job| job.failures.as_mut())
            {
                list.open = !list.open;
            }
        });
    }

    /// Paste learns its target only after reading the clipboard.
    pub(crate) fn set_subject(cx: &mut App, id: u64, subject: (String, usize)) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|center, _| {
            if let Some(job) = center.jobs.iter_mut().find(|job| job.id == id) {
                job.subject = Some(subject);
            }
        });
    }

    /// Periodic: record a speed sample; returns whether anything is still running (otherwise stop
    /// polling).
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        for job in self.jobs.iter_mut().filter(|job| job.running()) {
            // The progress writer and its tab are both gone (tab closed), so nobody will report a
            // result: treat it as finished.
            if Arc::strong_count(&job.progress) == 1 {
                job.progress.finish_work();
                job.state = JobState::Done {
                    took: job.started.elapsed(),
                };
                self.news.finished(job, now);
                self.ended.extend(job.notice());
                continue;
            }
            // Cancelled, and not stopped a while later: it is stuck in Windows (a drive that
            // doesn't answer), which may never return. The card says it is cancelled and the
            // jobs behind it on its drives go on; its thread stays until Windows lets go.
            if job.progress.cancel.load(Ordering::Relaxed) {
                let id = job.id;
                let since = *job.stopping_since.get_or_insert_with(|| {
                    log::info!("op {id}: cancel asked");
                    now
                });
                if now.duration_since(since) >= LET_GO_AFTER {
                    log::warn!(
                        "op {id} ({}): not stopped {:?} after cancel, stuck in Windows: let go",
                        job.verb,
                        now.duration_since(since)
                    );
                    crate::op_queue::let_go(&job.progress);
                    job.state = JobState::Cancelled;
                    continue;
                }
            }
            // Paused: no speed, and the time it stays paused doesn't count toward the time left,
            // which counts from `pace_from`: that moves on by the pause once it is resumed.
            if job.progress.pause.is_on() {
                job.paused_at.get_or_insert(now);
                job.samples.clear();
                continue;
            }
            if let Some(since) = job.paused_at.take() {
                job.pace_from += now.duration_since(since);
                job.samples.clear();
                continue;
            }
            // Waiting in the queue: no speed, and time spent waiting doesn't count.
            let queued = job.progress.queued.load(Ordering::Relaxed);
            let was_queued = std::mem::replace(&mut job.was_queued, queued);
            if queued || was_queued {
                job.started = now;
                job.pace_from = now;
                job.samples.clear();
                continue;
            }
            // Its work starts over (#678): what came before counts for neither speed nor time left.
            if job.progress.restart.swap(false, Ordering::Relaxed) {
                job.pace_from = now;
                job.samples.clear();
                continue;
            }
            job.samples
                .push_back((now, job.done_items(), job.bytes_so_far()));
            while job
                .samples
                .front()
                .is_some_and(|(at, _, _)| now.duration_since(*at) > RATE_WINDOW)
            {
                job.samples.pop_front();
            }
        }
        self.news.progress(&self.jobs, now);
        self.ticking = self.jobs.iter().any(Job::running);
        self.ticking
    }

    /// Makes every job `by` older than it is (tests).
    #[cfg(test)]
    pub(crate) fn backdate(cx: &mut App, by: Duration) {
        cx.update_global::<Self, _>(|center, _| {
            for job in &mut center.jobs {
                job.started = job.started.checked_sub(by).unwrap();
                job.pace_from = job.pace_from.checked_sub(by).unwrap();
            }
        });
    }

    /// What a screen reader is to be told of the jobs now, with the line's number
    /// ([`crate::op_news`]).
    pub(crate) fn news(cx: &App) -> Option<(usize, String)> {
        let (turn, line) = cx.try_global::<Self>()?.news.line()?;
        Some((turn, line.to_owned()))
    }

    /// Keep only the latest finished jobs.
    fn trim(&mut self) {
        // A card asking about permission waits on the user, like a running job.
        let kept = |job: &Job| job.running() || job.admin.is_some();
        let finished = self.jobs.iter().filter(|job| !kept(job)).count();
        let mut drop = finished.saturating_sub(HISTORY_MAX);
        self.jobs.retain(|job| {
            if drop > 0 && !kept(job) {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn jobs(cx: &App) -> &[Job] {
        cx.try_global::<Self>()
            .map_or(&[], |center| center.jobs.as_slice())
    }

    /// Finished while the list was closed and not yet seen: `Some(true)` if any failed.
    pub(crate) fn unseen(cx: &App) -> Option<bool> {
        cx.try_global::<Self>()?.unseen
    }

    pub(crate) fn mark_seen(cx: &mut App) {
        if cx.try_global::<Self>().is_some_and(|c| c.unseen.is_some()) {
            cx.update_global::<Self, _>(|center, _| center.unseen = None);
        }
    }

    /// Remove finished jobs from the list (running ones stay, and so do cards asking about
    /// permission).
    pub(crate) fn clear_finished(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.update_global::<Self, _>(|center, _| {
                center
                    .jobs
                    .retain(|job| job.running() || job.admin.is_some());
                center.unseen = None;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A move shows scissors in the toast and the operation center alike; copies a copy icon.
    #[test]
    fn a_move_shows_scissors() {
        use crate::assets::Icon;
        assert_eq!(op_icon("op.move"), Icon::Cut);
        assert_eq!(op_icon("op.copy"), Icon::Copy);
        assert_eq!(op_icon("op.recycle"), Icon::Trash);
    }

    /// A long name is what gets cut short in the list, never the item count (#403): in every
    /// language the name and the count are pieces of their own, and the pieces still read as the
    /// whole title.
    #[test]
    fn the_title_keeps_the_count_apart_from_the_name() {
        let name = "ClassifiedArchive-2026-final.zip";
        for locale in arke_lang::codes() {
            for verb in ["op.copy", "op.move", "op.recycle"] {
                let parts = title_parts(verb, Some((name, 1234)), locale);
                assert_eq!(parts.name, name, "{locale} {verb}: {parts:?}");
                assert!(
                    parts.tail.starts_with("1,234"),
                    "{locale} {verb}: the count leads its own piece: {parts:?}"
                );
                assert!(
                    !parts.before.contains("1,234") && !parts.between.contains("1,234"),
                    "{locale} {verb}: {parts:?}"
                );
                let whole = if verb == "op.recycle" {
                    t!(
                        "ops.recycle_many",
                        locale = locale,
                        name = name,
                        count = "1,234"
                    )
                } else {
                    t!(
                        "ops.subject_many",
                        locale = locale,
                        op = t!(verb, locale = locale),
                        name = name,
                        count = "1,234"
                    )
                };
                assert_eq!(parts.text(), whole, "{locale} {verb}");
            }
        }
        let one = title_parts("op.copy", Some((name, 1)), "en");
        assert_eq!((one.name.as_str(), one.tail.as_str()), (name, ""));
        assert_eq!(one.text(), "Copy “ClassifiedArchive-2026-final.zip”");
        // Paste before the clipboard is read: just the operation.
        assert_eq!(
            title_parts("op.paste", None, "en"),
            TitleParts {
                before: "Paste".to_owned(),
                ..TitleParts::default()
            }
        );
    }

    /// Recycling one big folder reports no finished item for a long time; the line says how many
    /// items the copy engine counted instead of a bare "getting ready".
    #[test]
    fn a_long_single_item_job_says_how_many_items_it_counted() {
        let progress = Arc::new(OpProgress::default());
        let job = Job {
            id: 1,
            verb: "op.recycle",
            subject: Some(("big".into(), 1)),
            progress: Arc::clone(&progress),
            started: Instant::now(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        assert_eq!(job.detail(), t!("ops.state_preparing"));
        progress.set_work_total(20_022, false);
        assert_eq!(job.detail(), tn!("ops.state_preparing_items", 20_022));
        // Too big for the Recycle Bin, and deleted for good once Windows had asked (#1132).
        let recycled = t!("ops.recycle_one", name = "big");
        assert_eq!(job.title(), recycled);
        progress.deleted_for_good.store(true, Ordering::Relaxed);
        assert!(
            job.title().contains(&*t!("op.delete_permanently")),
            "{}",
            job.title()
        );
    }

    /// A job counted in bytes that hasn't read any yet (a big file dragged out of a zip while
    /// File Explorer unpacks it) is getting ready, not getting 1,572,864,000 items ready (#456).
    #[test]
    fn a_job_counted_in_bytes_is_getting_ready_until_bytes_arrive() {
        let progress = Arc::new(OpProgress::default());
        let job = Job {
            id: 1,
            verb: "op.copy",
            subject: Some(("big.iso".into(), 1)),
            progress: Arc::clone(&progress),
            started: Instant::now(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        progress.set_work_total(1_572_864_000, true);
        assert_eq!(job.detail(), t!("ops.state_preparing"));
        progress.add_work_done(786_432_000);
        assert!(
            job.detail()
                .starts_with(&*t!("ops.state_percent", percent = 50))
        );
        // #1058: never "100%" while it runs, however close.
        progress.add_work_done(1_572_863_999 - 786_432_000);
        assert!(
            job.detail()
                .starts_with(&*t!("ops.state_percent", percent = 99))
        );
        progress.add_work_done(1);
        assert_eq!(job.detail(), t!("ops.state_finishing"));
    }

    /// #678: bytes coming with no total known (a virtual machine's tools bringing files over
    /// before Arke copies them) show how much has come instead of "Getting ready".
    #[test]
    fn bytes_coming_with_no_total_show_how_much_has_come() {
        let progress = Arc::new(OpProgress::default());
        let job = Job {
            id: 1,
            verb: "op.copy",
            subject: Some(("big.bin".into(), 1)),
            progress: Arc::clone(&progress),
            started: Instant::now(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        assert_eq!(job.detail(), t!("ops.state_preparing"));
        progress.bytes.store(947 << 20, Ordering::Relaxed);
        let size = arke_core::format::format_size(947 << 20);
        assert_eq!(job.detail(), t!("ops.state_received", size = size));
    }

    /// The toast's text in two lines: what is done, then the time left and the speed under it,
    /// once they are known. The operation center keeps them on one line, the time last.
    #[test]
    fn the_toast_puts_the_pace_on_a_line_of_its_own() {
        let progress = Arc::new(OpProgress::default());
        let now = Instant::now();
        let mut job = Job {
            id: 1,
            verb: "op.paste",
            subject: None,
            progress: Arc::clone(&progress),
            started: now.checked_sub(Duration::from_secs(20)).unwrap(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: now.checked_sub(Duration::from_secs(20)).unwrap(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        progress.done.store(226, Ordering::Relaxed);
        let done = tn!("ops.state_running", 226).into_owned();
        assert_eq!(job.toast_lines(), (done.clone(), None), "no pace known yet");
        assert_eq!(job.detail(), done);

        // Half done in 20 seconds, 136 MB in the last 2.
        progress.set_work(arke_platform::types::Work {
            done: 500,
            total: 1000,
            in_bytes: false,
        });
        job.samples
            .push_back((now.checked_sub(Duration::from_secs(2)).unwrap(), 100, 0));
        job.samples.push_back((now, 226, 136_000_000));
        let speed = job.speed_text().expect("a speed");
        let left = t!(
            "ops.eta",
            time = duration_text(round_eta(Duration::from_secs(20)))
        )
        .into_owned();
        let sep = t!("ops.separator").into_owned();
        assert_eq!(
            job.toast_lines(),
            (done.clone(), Some(format!("{left}{sep}{speed}")))
        );
        assert_eq!(job.detail(), format!("{done}{sep}{speed}{sep}{left}"));

        // Stopping: the state, and nothing under it.
        progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            job.toast_lines(),
            (t!("ops.state_stopping").into_owned(), None)
        );
    }

    #[test]
    fn rate_needs_time_and_movement() {
        assert_eq!(rate(600, Duration::from_secs(2)), Some(300.));
        assert_eq!(
            rate(600, Duration::from_millis(400)),
            None,
            "too short to count"
        );
        assert_eq!(
            rate(0, Duration::from_secs(3)),
            None,
            "no movement, no rate of 0/s"
        );
    }

    #[test]
    fn eta_waits_until_it_means_something() {
        // A quarter done in 10 seconds: 30 seconds left.
        assert_eq!(
            remaining(0.25, Duration::from_secs(10)),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            remaining(0.01, Duration::from_secs(10)),
            None,
            "just started"
        );
        assert_eq!(
            remaining(0.5, Duration::from_secs(1)),
            None,
            "not running long enough"
        );
        assert_eq!(
            remaining(1.0, Duration::from_secs(10)),
            None,
            "already done"
        );
    }

    #[test]
    fn eta_is_rounded_up_to_something_readable() {
        assert_eq!(round_eta(Duration::from_secs(3)), Duration::from_secs(5));
        assert_eq!(round_eta(Duration::from_secs(42)), Duration::from_secs(45));
        assert_eq!(round_eta(Duration::from_secs(61)), Duration::from_secs(120));
        assert_eq!(
            round_eta(Duration::from_millis(200)),
            Duration::from_secs(5)
        );
    }

    #[test]
    fn finished_history_is_capped_but_running_jobs_stay() {
        let job = |id: u64, state: JobState| Job {
            id,
            verb: "op.copy",
            subject: None,
            progress: Arc::new(OpProgress::default()),
            started: Instant::now(),
            state,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        let mut center = OpCenter::default();
        center.jobs.push(job(0, JobState::Running));
        for id in 1..=(HISTORY_MAX as u64 + 5) {
            center.jobs.push(job(id, JobState::Cancelled));
        }
        center.trim();
        assert_eq!(center.jobs.len(), HISTORY_MAX + 1);
        assert!(center.jobs[0].running(), "running jobs are never evicted");
        assert_eq!(center.jobs[1].id, 6, "the oldest are evicted");
    }

    /// A cancelled job that doesn't stop (stuck in Windows) is let go after a few seconds: its card
    /// says cancelled and it no longer counts as running (a quit waits no more); one that stops in
    /// time isn't.
    #[test]
    fn a_cancelled_job_stuck_in_windows_is_let_go() {
        let mut center = OpCenter::default();
        let progress = Arc::new(OpProgress::default());
        center.jobs.push(Job {
            id: 1,
            verb: "op.copy",
            subject: None,
            progress: Arc::clone(&progress),
            started: Instant::now(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        });
        assert!(center.tick(), "running");
        assert_eq!(center.jobs[0].stopping_since, None, "not cancelled yet");
        progress.cancel.store(true, Ordering::Relaxed);
        assert!(center.tick());
        assert!(center.jobs[0].running(), "just cancelled: still stopping");
        assert!(center.jobs[0].stopping_since.is_some());
        center.jobs[0].stopping_since = Instant::now().checked_sub(LET_GO_AFTER);
        assert!(!center.tick(), "nothing runs once it is let go");
        assert_eq!(center.jobs[0].state, JobState::Cancelled);
    }

    /// Time spent waiting in the queue doesn't count toward the job's duration or speed.
    #[test]
    fn the_clock_starts_when_a_queued_job_leaves_the_queue() {
        let mut center = OpCenter::default();
        let progress = Arc::new(OpProgress::default());
        progress.queued.store(true, Ordering::Relaxed);
        let long_ago = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        center.jobs.push(Job {
            id: 1,
            verb: "op.copy",
            subject: None,
            progress: Arc::clone(&progress),
            started: long_ago,
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        });
        assert!(center.jobs[0].queued());
        assert!(center.tick());
        assert!(center.jobs[0].started > long_ago, "waiting doesn't count");
        assert!(center.jobs[0].samples.is_empty());
        let waited = center.jobs[0].started;
        progress.queued.store(false, Ordering::Relaxed);
        center.tick();
        assert!(
            center.jobs[0].started >= waited,
            "restarted once it left the queue"
        );
        center.tick();
        assert_eq!(center.jobs[0].samples.len(), 1, "now measured");
    }

    /// #678: once the work starts over (a paste copying what a virtual machine brought over),
    /// the time left counts from then, while the time it took in all still counts from the start.
    #[test]
    fn the_time_left_counts_from_where_the_work_started_over() {
        let mut center = OpCenter::default();
        let progress = Arc::new(OpProgress::default());
        let long_ago = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        center.jobs.push(Job {
            id: 1,
            verb: "op.paste",
            subject: None,
            progress: Arc::clone(&progress),
            started: long_ago,
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: long_ago,
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        });
        progress.set_work(arke_platform::types::Work {
            done: 50,
            total: 100,
            in_bytes: false,
        });
        center.tick();
        let before = center.jobs[0].remaining().unwrap();
        assert!(
            before >= Duration::from_secs(50),
            "half in a minute: {before:?}"
        );
        progress.restart.store(true, Ordering::Relaxed);
        center.tick();
        assert!(!progress.restart.load(Ordering::Relaxed), "taken back");
        // Counted from now: too soon to tell, as at any job's start.
        assert_eq!(center.jobs[0].remaining(), None);
        assert!(center.jobs[0].pace_from > long_ago);
        assert_eq!(
            center.jobs[0].started, long_ago,
            "the time it took counts it all"
        );
        assert!(
            center.jobs[0].samples.is_empty(),
            "the speed starts over too"
        );
    }

    /// A long job is read out once under way, then at every tenth of its work but not more often
    /// than every ten seconds, and when it is done; a short one, a paused one, and one that gets
    /// nowhere are not.
    #[test]
    fn a_long_job_is_read_out_now_and_then() {
        let progress = Arc::new(OpProgress::default());
        let start = Instant::now();
        let mut job = Job {
            id: 7,
            verb: "op.copy",
            subject: Some(("big.iso".into(), 1)),
            progress: Arc::clone(&progress),
            started: start,
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: start.checked_sub(Duration::from_secs(60)).unwrap(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        let mut news = crate::op_news::OpNews::default();
        // Whether a line came `secs` after the start with `done` percent, and which.
        let at = |news: &mut crate::op_news::OpNews, job: &Job, secs: u64, done: u64| {
            progress.set_work(arke_platform::types::Work {
                done,
                total: 100,
                in_bytes: false,
            });
            let before = news.line().map(|(turn, _)| turn);
            // Lines are dated now, so they stay fresh for this test.
            news.progress(std::slice::from_ref(job), start + Duration::from_secs(secs));
            news.line()
                .filter(|(turn, _)| Some(*turn) != before)
                .map(|(_, line)| line.to_owned())
        };
        assert_eq!(
            at(&mut news, &job, 2, 4),
            None,
            "it may be over in a moment"
        );
        let first = at(&mut news, &job, 5, 8).expect("under way");
        assert!(first.contains("big.iso"), "{first}");
        assert!(
            first.contains(&*t!("ops.state_percent", percent = 8)),
            "{first}"
        );
        assert_eq!(at(&mut news, &job, 12, 15), None, "too soon");
        assert!(at(&mut news, &job, 16, 19).is_some(), "the next tenth");
        assert_eq!(at(&mut news, &job, 60, 19), None, "no further");
        crate::op_queue::pause_job(&job.progress, true);
        assert_eq!(at(&mut news, &job, 70, 40), None, "paused");
        crate::op_queue::pause_job(&job.progress, false);
        assert!(at(&mut news, &job, 71, 40).is_some());

        job.state = JobState::Done {
            took: Duration::from_secs(90),
        };
        news.finished(&job, Instant::now());
        let (_, done) = news.line().expect("done");
        assert!(done.contains(&job.detail()), "{done}");

        // A short one ends without a word.
        let mut quiet = crate::op_news::OpNews::default();
        job.state = JobState::Done {
            took: Duration::from_secs(2),
        };
        quiet.finished(&job, Instant::now());
        assert_eq!(quiet.line(), None);
        // Unless it is a command's, which is asked for (#2203).
        quiet.expect(job.id);
        quiet.finished(&job, Instant::now());
        let (_, done) = quiet.line().expect("asked for");
        assert!(done.contains(&job.detail()), "{done}");
    }

    /// A paused job says so, with neither speed nor time left, and shows yellow on the taskbar;
    /// resumed, the time it stayed paused doesn't count toward the time left.
    #[test]
    fn the_time_left_leaves_out_the_time_paused() {
        let mut center = OpCenter::default();
        let progress = Arc::new(OpProgress::default());
        let long_ago = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        center.jobs.push(Job {
            id: 1,
            verb: "op.copy",
            subject: None,
            progress: Arc::clone(&progress),
            started: long_ago,
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: long_ago,
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        });
        progress.set_work(arke_platform::types::Work {
            done: 50,
            total: 100,
            in_bytes: false,
        });
        center.tick();
        let before = center.jobs[0].remaining().unwrap();
        assert!(
            before >= Duration::from_secs(55),
            "half in a minute: {before:?}"
        );

        crate::op_queue::pause_job(&progress, true);
        center.tick();
        let job = &center.jobs[0];
        assert!(job.paused() && job.can_pause(), "Resume is offered");
        assert_eq!(job.remaining(), None);
        assert_eq!(job.speed_text(), None);
        // Paused first, then how far it got, then how much of how much.
        let paused = format!(
            "{}{}{}",
            t!("ops.state_paused"),
            t!("ops.separator"),
            t!("ops.state_percent", percent = 50)
        );
        assert!(job.detail().starts_with(&paused), "{}", job.detail());
        let (_, under) = job.toast_lines();
        assert!(
            under.is_some_and(|u| u.contains(" / ")),
            "the amount under it"
        );
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Paused(50));

        // Paused for half a minute, then resumed: counted from 30 s later, half done in 30 s.
        center.jobs[0].paused_at = Instant::now().checked_sub(Duration::from_secs(30));
        crate::op_queue::pause_job(&progress, false);
        center.tick();
        let job = &center.jobs[0];
        assert!(!job.paused());
        assert!(job.pace_from >= long_ago + Duration::from_secs(30));
        assert_eq!(job.started, long_ago, "the time it took counts it all");
        let after = job.remaining().unwrap();
        assert!(
            after <= Duration::from_secs(35),
            "the pause left out: {after:?} (before {before:?})"
        );
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Percent(50));

        // Cancelled while paused: it stops rather than waiting to be resumed.
        crate::op_queue::pause_job(&progress, true);
        progress.request_cancel();
        assert!(!progress.pause.is_on());
        assert_eq!(center.jobs[0].detail(), t!("ops.state_stopping"));
        assert!(!center.jobs[0].can_pause());
    }

    /// A job waiting behind others says where it stands in the line.
    #[test]
    fn a_queued_job_shows_its_place_in_line() {
        let progress = Arc::new(OpProgress::default());
        progress.queued.store(true, Ordering::Relaxed);
        let job = Job {
            id: 1,
            verb: "op.move",
            subject: None,
            progress: Arc::clone(&progress),
            started: Instant::now(),
            state: JobState::Running,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        assert_eq!(job.detail(), t!("ops.state_queued"), "no count yet");
        progress.queue_place.store(2, Ordering::Relaxed);
        progress.queue_total.store(1, Ordering::Relaxed);
        assert_eq!(job.detail(), t!("ops.state_queued"), "alone in the line");
        progress.queue_total.store(5, Ordering::Relaxed);
        assert_eq!(
            job.detail(),
            t!("ops.state_queued_at", place = 2, total = 5)
        );
    }

    /// The taskbar button adds up the running jobs: a marquee until work is reported, then the
    /// share done (never 100), yellow while a card asks about permission, nothing when none runs
    /// (#895).
    #[test]
    fn the_taskbar_adds_up_the_running_jobs() {
        let job = |id: u64, state: JobState| Job {
            id,
            verb: "op.copy",
            subject: None,
            progress: Arc::new(OpProgress::default()),
            started: Instant::now(),
            state,
            undo: None,
            redo: None,
            retry: None,
            admin: None,
            failures: None,
            answers: Vec::new(),
            was_queued: false,
            pace_from: Instant::now(),
            stopping_since: None,
            paused_at: None,
            samples: VecDeque::new(),
        };
        let mut center = OpCenter::default();
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Off);
        center.jobs.push(job(1, JobState::Cancelled));
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Off, "none runs");
        center.jobs.push(job(2, JobState::Running));
        center.jobs.push(job(3, JobState::Running));
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Indeterminate);
        let (a, b) = (&center.jobs[1].progress, &center.jobs[2].progress);
        a.set_work_total(100, false);
        b.set_work_total(300, false);
        a.add_work_done(100);
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Percent(25));
        b.add_work_done(300);
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Percent(99));
        center.jobs[1].state = JobState::Cancelled;
        center.jobs[2].state = JobState::Cancelled;
        assert_eq!(center.taskbar_progress(), TaskbarProgress::Off);
    }

    /// The starting tab closed and the background work finished: nobody reports, so the next poll
    /// treats it as done.
    #[test]
    fn orphaned_jobs_are_closed_out() {
        let mut center = OpCenter::default();
        let held = Arc::new(OpProgress::default());
        for (id, progress) in [(1, Arc::clone(&held)), (2, Arc::new(OpProgress::default()))] {
            center.jobs.push(Job {
                id,
                verb: "op.recycle",
                subject: None,
                progress,
                started: Instant::now(),
                state: JobState::Running,
                undo: None,
                redo: None,
                retry: None,
                admin: None,
                failures: None,
                answers: Vec::new(),
                was_queued: false,
                pace_from: Instant::now(),
                stopping_since: None,
                paused_at: None,
                samples: VecDeque::new(),
            });
        }
        assert!(center.tick(), "one is still running");
        assert!(center.jobs[0].running());
        assert!(matches!(center.jobs[1].state, JobState::Done { .. }));
        drop(held);
        assert!(!center.tick());
    }
}
