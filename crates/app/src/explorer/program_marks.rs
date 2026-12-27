// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs mark the items shown with (#743): a sync client's check, the lock of a
//! program that encrypts files. File Explorer draws these over an icon's corner; here they stand
//! after the name, with Git's and the cloud's.
//!
//! - Only the items on screen are asked about, on a background thread for each program, so one
//!   that takes its time holds up nothing but its own marks (`overlay_host.rs`). What was scrolled
//!   past while it answered is forgotten.
//! - A program is asked about one item first, then about as many at once as it answers without
//!   a wait to notice ([`ASK_GAP`]).
//! - One that didn't answer in time is left alone for a while and then asked again about what is
//!   drawn, first about what it wasn't silent on.
//! - They are asked again when the listing changes, when a program tells the shell that an item
//!   looks different, and when the window is come back to. What was known stays until then.
//! - Nothing is asked about an item that is online-only, nor shown on it: some programs read a file
//!   to tell its mark, which downloads it (#2836). `overlay_host.rs` looks once more before it asks.
//! - Marks for Git and Subversion are not asked for in a working copy, nor shown on one seen from
//!   the folder it is in: Arke reads those itself (`version_marks.rs`).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::Entry;
use gpui::{Context, RenderImage, SharedString, Task};

use super::{Explorer, spawn_thread};
use crate::shell::{MarkSource, MarksAnswer};
use crate::theme;

/// Shortest time between two rounds of questions while a folder keeps changing, and about how long
/// one question should take to answer.
const ASK_GAP: Duration = Duration::from_millis(500);

/// A program's mark on an item.
#[derive(Clone)]
pub(in crate::explorer) struct ProgramMark {
    pub(super) program: SharedString,
    pub(super) picture: Arc<RenderImage>,
}

/// This tab's marks.
#[derive(Default)]
pub(crate) struct ProgramMarks {
    /// The programs that have any; `None` until that is known.
    programs: Option<Vec<Program>>,
    /// They are being looked up.
    finding: bool,
    /// The folder the marks are of, and the listing's version when they were last asked for.
    dir: Option<PathBuf>,
    version: Option<u64>,
    /// Answers of an earlier round are asked for again.
    round: u64,
    /// Changes with the marks ([`Explorer::states_stamp`]).
    revision: u64,
    /// The programs are asked at the end of this frame.
    due: bool,
    /// When this round began.
    began: Option<Instant>,
    /// The next round waits for this.
    wait: Option<Task<()>>,
    /// Hears what programs tell the shell of the folder.
    following: Option<Following>,
}

struct Following {
    _notices: Box<dyn Send>,
    _heard: Task<()>,
}

/// What one program was asked.
struct Program {
    source: MarkSource,
    /// It is asked nothing more.
    off: bool,
    /// It didn't answer in time: it is asked nothing until then.
    rests_until: Option<Instant>,
    /// The items a question is out about, and the round it was asked in.
    out: Vec<Arc<str>>,
    out_round: u64,
    /// The items drawn last it is still to be asked about.
    next: Vec<(Arc<str>, u32)>,
    /// How many of them it is asked about at once.
    part: usize,
    /// The answers by row name, with the round they are of.
    marks: HashMap<Arc<str>, (u64, Option<Arc<RenderImage>>)>,
    /// How long the last answer took.
    took: Duration,
}

impl Program {
    fn new(source: MarkSource) -> Self {
        Self {
            source,
            off: false,
            rests_until: None,
            out: Vec::new(),
            out_round: 0,
            next: Vec::new(),
            part: 1,
            marks: HashMap::new(),
            took: Duration::ZERO,
        }
    }

    /// Whether it can be asked now: not while it answers another question or is left alone.
    fn ready(&self) -> bool {
        !self.off
            && self.out.is_empty()
            && self.rests_until.is_none_or(|until| until <= Instant::now())
    }

    /// The items to ask about now: those never answered for first, then those whose answer is the
    /// oldest, so that a slow one gets to all of them while a folder keeps changing.
    fn next_part(&mut self) -> Vec<(Arc<str>, u32)> {
        let Self {
            next, marks, part, ..
        } = self;
        next.sort_by_key(|(name, _)| marks.get(name).map(|(round, _)| *round));
        let rest = next.split_off(next.len().min(*part));
        std::mem::replace(next, rest)
    }

    /// It answered for `asked` items in `took`: how many it is asked about next.
    fn answered(&mut self, asked: usize, took: Duration) {
        self.took = took;
        if took > ASK_GAP {
            self.part = (asked / 2).max(1);
        } else if took <= ASK_GAP / 2 {
            self.part = self.part.max(asked * 2);
        }
    }

    /// Takes over the marks of `names`, asked for in `round`. Whether any of them looks different.
    fn take_marks(
        &mut self,
        round: u64,
        names: Vec<Arc<str>>,
        marks: Vec<Option<Arc<RenderImage>>>,
    ) -> bool {
        let mut changed = false;
        for (name, mark) in names.into_iter().zip(marks) {
            let before = self.marks.get(&name).and_then(|(_, mark)| mark.as_ref());
            changed |= before.map(Arc::as_ptr) != mark.as_ref().map(Arc::as_ptr);
            self.marks.insert(name, (round, mark));
        }
        changed
    }
}

/// What a program was asked about.
struct Question {
    dir: PathBuf,
    round: u64,
    names: Vec<Arc<str>>,
}

impl ProgramMarks {
    /// The programs whose marks are shown on an item; `ours`: Arke has one of version control.
    fn shown(&self, ours: bool) -> impl Iterator<Item = &Program> {
        self.programs
            .iter()
            .flatten()
            .filter(move |program| !(program.off || ours && program.source.versions))
    }

    /// The marks of the row `name` ([`Self::shown`]).
    fn of(&self, name: &str, ours: bool) -> Vec<ProgramMark> {
        self.shown(ours)
            .filter_map(|program| {
                Some(ProgramMark {
                    program: program.source.name.clone(),
                    picture: Arc::clone(program.marks.get(name)?.1.as_ref()?),
                })
            })
            .collect()
    }

    /// How many marks the row `name` has ([`Self::shown`]).
    pub(super) fn count(&self, name: &str, ours: bool) -> usize {
        self.shown(ours)
            .filter(|program| {
                let mark = program.marks.get(name);
                mark.is_some_and(|(_, picture)| picture.is_some())
            })
            .count()
    }

    /// Counts the changes of the marks.
    pub(super) const fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether any program is asked: else nothing is looked up for each item drawn.
    fn any(&self) -> bool {
        self.programs
            .as_ref()
            .is_some_and(|programs| programs.iter().any(|program| !program.off))
    }
}

impl Explorer {
    /// The marks of the rows `names`, in their order; none when no program has any.
    pub(super) fn program_marks_of(&self, names: &[Arc<str>]) -> Vec<Vec<ProgramMark>> {
        if !self.program_marks.any() {
            return Vec::new();
        }
        names
            .iter()
            .map(|name| self.program_marks.of(name, self.version_marks.marks(name)))
            .collect()
    }

    /// Before each render: follows the folder shown.
    pub(super) fn sync_program_marks(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .model
            .as_ref()
            .filter(|_| self.display.status_marks && !self.off_disk());
        let Some(model) = shown else {
            if self.program_marks.dir.is_some() {
                // The programs known are found again at no cost.
                self.program_marks = ProgramMarks::default();
            }
            return;
        };
        let (path, version) = (&model.path, model.version);
        if self.program_marks.programs.is_none() {
            if !self.program_marks.finding {
                self.program_marks.finding = true;
                self.find_mark_programs(cx);
            }
            return;
        }
        if self.program_marks.dir.as_deref() != Some(path.as_path()) {
            let marks = &mut self.program_marks;
            marks.dir = Some(path.clone());
            marks.version = Some(version);
            marks.round += 1;
            marks.revision += 1;
            marks.wait = None;
            marks.following = None;
            for program in marks.programs.iter_mut().flatten() {
                program.marks.clear();
                program.next.clear();
            }
            if marks.any() {
                self.follow_marks(path.clone(), cx);
            }
        } else if self.program_marks.version != Some(version) {
            self.program_marks.version = Some(version);
            self.ask_marks_again(cx);
        }
    }

    fn find_mark_programs(&self, cx: &Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded(1);
        spawn_thread("program-marks-find", move || {
            let _ = tx.send(shell.mark_sources());
        });
        cx.spawn(async move |this, cx| {
            let Ok(sources) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let programs = sources.into_iter().map(Program::new).collect();
                this.program_marks.programs = Some(programs);
                cx.notify();
            });
        })
        .detach();
    }

    /// Hears what programs tell the shell of the items in `dir`.
    fn follow_marks(&self, dir: PathBuf, cx: &Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded(1);
        let (notice_tx, notice_rx) = flume::bounded(1);
        let asked = dir.clone();
        spawn_thread("program-marks-follow", move || {
            let heard = Box::new(move || {
                // One waiting to be heard says as much as ten.
                let _ = notice_tx.try_send(());
            });
            let _ = tx.send(shell.follow_marks(&asked, heard));
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(notices)) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.program_marks.dir.as_deref() != Some(dir.as_path()) {
                    return;
                }
                let heard = cx.spawn(async move |this, cx| {
                    while notice_rx.recv_async().await.is_ok() {
                        if this.update(cx, Self::ask_marks_again).is_err() {
                            break;
                        }
                    }
                });
                this.program_marks.following = Some(Following {
                    _notices: notices,
                    _heard: heard,
                });
            });
        })
        .detach();
    }

    /// The items on screen are asked about again, once the last round is a moment ago: as long as
    /// the slowest program took for it, at least.
    pub(crate) fn ask_marks_again(&mut self, cx: &mut Context<Self>) {
        let marks = &mut self.program_marks;
        if !marks.any() || marks.wait.is_some() {
            return;
        }
        let programs = marks.programs.iter().flatten();
        let gap = programs
            .filter(|program| !program.off)
            .map(|program| program.took)
            .fold(ASK_GAP, Duration::max);
        let left = marks
            .began
            .map_or(Duration::ZERO, |began| gap.saturating_sub(began.elapsed()));
        if left.is_zero() {
            marks.round += 1;
            cx.notify();
            return;
        }
        marks.wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            let _ = this.update(cx, |this, cx| {
                this.program_marks.wait = None;
                this.program_marks.round += 1;
                cx.notify();
            });
        }));
    }

    /// The items `range` of `entries` are on screen: asks the programs about those they weren't
    /// asked about in this round.
    pub(super) fn marked_items_shown(
        &mut self,
        entries: &[Entry],
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.program_marks.any() {
            return;
        }
        let Some(dir) = self.program_marks.dir.clone() else {
            return;
        };
        if self.current_path() != Some(dir.as_path()) || !self.media_ok(&dir, cx) {
            return;
        }
        // Known only once Arke has looked for one.
        let in_working_copy = self.version_marks.is_working_copy();
        let round = self.program_marks.round;
        // The list may ask for rows past the end.
        let end = range.end.min(entries.len());
        let shown = entries.get(range.start.min(end)..end).unwrap_or_default();
        let mut any = false;
        let mut lost = false;
        // The first part of this frame: what an earlier one drew may be off screen now.
        let first = !self.program_marks.due;
        for program in self.program_marks.programs.iter_mut().flatten() {
            if first {
                program.next.clear();
            }
            if program.off || (program.source.versions && in_working_copy != Some(false)) {
                continue;
            }
            for entry in shown {
                if entry.is_cloud_placeholder() {
                    // Its mark is asked for anew once it is back on this PC.
                    let mark = program.marks.remove(&entry.name);
                    lost |= mark.is_some_and(|(_, picture)| picture.is_some());
                    continue;
                }
                if program.source.versions && self.version_marks.marks(&entry.name) {
                    continue;
                }
                let known = program.marks.get(&entry.name);
                let asked = program.out_round == round && program.out.contains(&entry.name);
                if known.is_none_or(|(known, _)| *known != round)
                    && !asked
                    && program.next.iter().all(|(name, _)| *name != entry.name)
                {
                    let name = Arc::clone(&entry.name);
                    program.next.push((name, entry.attributes));
                }
            }
            any |= !program.next.is_empty();
        }
        if lost {
            self.program_marks.revision += 1;
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, |_, cx| cx.notify()));
        }
        // A frame draws the list in parts (its first row alone, to measure it): asked at its end.
        if any && !std::mem::replace(&mut self.program_marks.due, true) {
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, Self::ask_mark_programs));
        }
    }

    /// Asks each program about some of the items it wasn't asked about yet ([`Program::next`]); one
    /// that is still asked about others, once it answered.
    fn ask_mark_programs(&mut self, cx: &mut Context<Self>) {
        self.program_marks.due = false;
        let Some(dir) = self.program_marks.dir.clone() else {
            return;
        };
        let round = self.program_marks.round;
        let px = crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        let mut asked = false;
        for (at, program) in self.program_marks.programs.iter_mut().flatten().enumerate() {
            if program.next.is_empty() || !program.ready() {
                continue;
            }
            let items = program.next_part();
            program.out = items.iter().map(|(name, _)| Arc::clone(name)).collect();
            program.out_round = round;
            asked = true;
            let question = Question {
                dir: dir.clone(),
                round,
                names: program.out.clone(),
            };
            let shell = Arc::clone(&self.services.shell);
            let (tx, rx) = flume::bounded(1);
            let folder = dir.clone();
            spawn_thread("program-marks", move || {
                let started = Instant::now();
                let answer = shell.marks_from(at, &folder, &items, px);
                let _ = tx.send((answer, started.elapsed()));
            });
            cx.spawn(async move |this, cx| {
                // Without an answer the thread failed, which says nothing about the program.
                let (answer, took) = rx
                    .recv_async()
                    .await
                    .unwrap_or((MarksAnswer::Waiting(ASK_GAP), Duration::ZERO));
                let _ = this.update(cx, |this, cx| {
                    this.marks_answered(at, question, answer, took, cx);
                });
            })
            .detach();
        }
        if asked {
            self.program_marks.began = Some(Instant::now());
        }
    }

    /// The program at `at` was asked `question`: takes over its `answer`, which took `took`, and
    /// asks on.
    fn marks_answered(
        &mut self,
        at: usize,
        question: Question,
        answer: MarksAnswer,
        took: Duration,
        cx: &mut Context<Self>,
    ) {
        let Question { dir, round, names } = question;
        let here = self.program_marks.dir.as_deref() == Some(dir.as_path());
        let programs = self.program_marks.programs.as_mut();
        let Some(program) = programs.and_then(|programs| programs.get_mut(at)) else {
            return;
        };
        program.out.clear();
        let changed = match answer {
            MarksAnswer::Marks(marks) => {
                program.answered(names.len(), took);
                here && program.take_marks(round, names, marks)
            }
            MarksAnswer::Silent(wait) => {
                program.part = 1;
                program.rests_until = Some(Instant::now() + wait);
                if here {
                    // Not again in this round, so that the others on screen have their turn. Their
                    // marks stay as they were.
                    for name in names {
                        program.marks.entry(name).or_default().0 = round;
                    }
                }
                false
            }
            MarksAnswer::Waiting(wait) => {
                program.rests_until = Some(Instant::now() + wait);
                false
            }
            MarksAnswer::Off => {
                program.off = true;
                true
            }
        };
        if changed {
            self.program_marks.revision += 1;
            cx.notify();
        }
        self.ask_mark_programs(cx);
    }
}
