// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Deleting to the Recycle Bin with Arke's progress.
//!
//! The items are told apart before any of them moves ([`Limits::sort`]), and each part goes its
//! own way, in this order, so that whoever says no still has everything (#1132):
//!
//! 1. What doesn't fit its drive's bin is asked about ([`BinQuestion`]). A no ends the delete with
//!    nothing touched; otherwise what fits goes on, and whoever asked deletes the rest for good if
//!    that was the answer.
//! 2. What can't be weighed (a sync client's folder not filled in yet, a bin whose limit can't be
//!    read) is Windows', with everything else on its drive: Windows asks if it must. A no there
//!    ends the delete too.
//! 3. The rest fits. The fast Recycle Bin moves what it can (`windows/fast_recycle.rs`), and the
//!    copy engine, with nothing left to ask, what it can't.
//!
//! A sync client may let nothing out of its folder, and the bin is outside it: the engine then
//! fails with "access to the cloud file is denied" (a phone's folder, #2143). Those items are
//! reported as having no Recycle Bin ([`without_bin`]), so Arke asks about deleting them for good
//! as it does on such a drive; nothing here deletes them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use arke_core::failure::FailReason;

use super::engine::{EngineUndo, perform_recorded};
use super::perform::{and_then, put_back, with_fast, with_too_big};
use super::{HIDE_PROGRESS, WINDOWS_ASKS};
use crate::error::PlatformError;
use crate::types::{
    BinAnswer, BinQuestion, FileOp, ItemFailure, OpOutcome, OpProgress, Undo, WindowRef,
};
use crate::windows::fast_recycle::{Batch, Fit, Item, Limits, Outcome, Sorted};

/// How a delete ended, and what undoes what it did.
type Ended = (Result<OpOutcome, PlatformError>, Option<Undo>);

/// Recycles items through the copy engine; `true` where Windows may have to ask about them.
type Engine<'a> =
    dyn FnMut(&[PathBuf], bool) -> (Result<OpOutcome, PlatformError>, EngineUndo) + 'a;

/// Recycles `paths`, with progress reported to `progress`. Background thread.
pub(super) fn recycle_tracked(
    paths: &[PathBuf],
    owner: Option<WindowRef>,
    progress: &Arc<OpProgress>,
) -> Ended {
    let mut engine = |paths: &[PathBuf], windows_asks: bool| {
        let op = FileOp::Delete {
            paths: paths.to_vec(),
            recycle: true,
        };
        HIDE_PROGRESS.set(true);
        WINDOWS_ASKS.set(windows_asks);
        let ran = perform_recorded(&op, owner, false, Some(Arc::clone(progress)), None, false);
        WINDOWS_ASKS.set(false);
        HIDE_PROGRESS.set(false);
        ran
    };
    let batch = Batch::tracked(progress);
    recycle(paths, &mut Limits::default(), batch, progress, &mut engine)
}

/// [`recycle_tracked`], with the bins' `limits`, the fast Recycle Bin's `batch` (`None` with it
/// off) and the copy `engine` given.
fn recycle(
    paths: &[PathBuf],
    limits: &mut Limits,
    batch: Option<Batch>,
    progress: &OpProgress,
    engine: &mut Engine<'_>,
) -> Ended {
    let (result, undo) = if let [one] = paths {
        recycle_one(one, limits, batch, progress, engine)
    } else {
        recycle_many(paths, limits, batch, progress, engine)
    };
    (without_bin(paths, result), undo)
}

/// `result` of recycling `paths`, with the ones their sync client kept from leaving its folder
/// reported as having no Recycle Bin (module docs). One failing inside a folder of `paths` stands
/// for that folder, which didn't go either.
fn without_bin(
    paths: &[PathBuf],
    result: Result<OpOutcome, PlatformError>,
) -> Result<OpOutcome, PlatformError> {
    use windows::Win32::Foundation::ERROR_CLOUD_FILE_ACCESS_DENIED;
    let Err(PlatformError::Items { failed }) = result else {
        return result;
    };
    let hresult = ERROR_CLOUD_FILE_ACCESS_DENIED
        .to_hresult()
        .0
        .cast_unsigned();
    let refused = |failure: &ItemFailure| {
        failure
            .code
            .is_some_and(|code| code == hresult || code == ERROR_CLOUD_FILE_ACCESS_DENIED.0)
    };
    let mut kept: Vec<ItemFailure> = Vec::new();
    let mut out = Vec::with_capacity(failed.len());
    for mut failure in failed {
        let item = refused(&failure)
            .then(|| {
                let path = arke_core::path::unverbatim(&failure.path);
                paths
                    .iter()
                    .find(|item| arke_core::path::is_within(&path, item))
            })
            .flatten();
        let Some(item) = item else {
            out.push(failure);
            continue;
        };
        if kept.iter().all(|other| other.path != *item) {
            failure.path.clone_from(item);
            failure.reason = FailReason::NoRecycleBin;
            kept.push(failure);
        }
    }
    if let Some(first) = kept.first() {
        let provider = first
            .path
            .parent()
            .and_then(crate::windows::cloud::sync_root_provider);
        log::info!(
            "recycle: the copy engine was refused {} items (error 395: they may not leave their \
             sync root), sync provider {provider:?}; to be asked about deleting them for good",
            kept.len()
        );
    }
    out.extend(kept);
    Err(PlatformError::Items { failed: out })
}

/// [`recycle`] for more than one item.
fn recycle_many(
    paths: &[PathBuf],
    limits: &mut Limits,
    batch: Option<Batch>,
    progress: &OpProgress,
    engine: &mut Engine<'_>,
) -> Ended {
    let started = Instant::now();
    let Some(mut sorted) = limits.sort(paths, progress) else {
        return (Ok(OpOutcome::Cancelled), None);
    };
    if !sorted.over.is_empty() || !sorted.windows.is_empty() {
        log::info!(
            "recycle: {} items weighed in {:?}: {} don't fit, {} are Windows' to ask about",
            paths.len(),
            started.elapsed(),
            sorted.over.len(),
            sorted.windows.len()
        );
    }
    let over = std::mem::take(&mut sorted.over);
    let Some(kept) = ask_over(paths.len(), over, progress) else {
        return (Ok(OpOutcome::Cancelled), None);
    };
    // Only from here on, not while the user thinks about it.
    let fits = sorted.fits.iter().map(|item| item.path.as_path());
    let going = sorted.windows.iter().map(PathBuf::as_path).chain(fits);
    let _watches = arke_core::watches::hold(going);
    let (result, undo) = recycle_sorted(sorted, batch, progress, engine);
    (with_too_big(result, kept), undo)
}

/// Recycles one item. It needs no sorting: whether it fits is known before it moves anyway.
fn recycle_one(
    path: &Path,
    limits: &mut Limits,
    mut batch: Option<Batch>,
    progress: &OpProgress,
    engine: &mut Engine<'_>,
) -> Ended {
    let stop = || progress.cancel.load(Ordering::Relaxed);
    progress.wait_if_paused();
    if stop() {
        return (Ok(OpOutcome::Cancelled), None);
    }
    let watches = arke_core::watches::hold([path]);
    let began = Instant::now();
    let outcome = batch.as_mut().map(|batch| batch.recycle(path, None));
    if let Some(batch) = batch {
        batch.finish();
    }
    let fit = match outcome {
        Some(Outcome::Recycled(now)) => {
            note_fast(progress, began);
            progress.log.ran("fast recycle");
            let back = put_back(path, &now).map(|item| Undo::PutBack(vec![item]));
            return (Ok(OpOutcome::Done), back);
        }
        Some(Outcome::TooBig) => Fit::TooBig,
        Some(Outcome::Engine { size }) => limits.take(path, size, &stop),
        None => limits.take(path, None, &stop),
    };
    // Cancelled while it was weighed, or while the bin was counted (#1163).
    if stop() {
        return (Ok(OpOutcome::Cancelled), None);
    }
    if fit == Fit::TooBig {
        drop(watches);
        return match ask_over(1, vec![path.to_path_buf()], progress) {
            Some(kept) => (with_too_big(Ok(OpOutcome::Done), kept), None),
            None => (Ok(OpOutcome::Cancelled), None),
        };
    }
    let (result, undo) = engine(&[path.to_path_buf()], fit == Fit::Unsure);
    (result, undo.recorded())
}

/// Recycles what [`Limits::sort`] left to recycle: Windows' share first, then what fits. The items
/// that don't fit aren't touched.
fn recycle_sorted(
    sorted: Sorted,
    mut batch: Option<Batch>,
    progress: &OpProgress,
    engine: &mut Engine<'_>,
) -> Ended {
    let Sorted { windows, fits, .. } = sorted;
    let mut first = Ok(OpOutcome::Done);
    let mut undo = EngineUndo::Recorded(None);
    if !windows.is_empty() {
        let (result, undone) = engine(&windows, true);
        if said_no(&windows, &result) {
            log::info!("recycle: Windows' share wasn't all deleted; nothing else is");
            return (result, undone.recorded());
        }
        first = result;
        undo = undone;
    }
    let stop = || progress.cancel.load(Ordering::Relaxed);
    let mut fast = Vec::new();
    let mut too_big = Vec::new();
    let mut left = Vec::new();
    let mut cancelled = false;
    for Item { path, bytes, read } in fits {
        // Like the engine: stop before the next item; what is in the bin stays there, and undo
        // puts it back. Paused, it waits here.
        progress.wait_if_paused();
        if stop() {
            cancelled = true;
            break;
        }
        let began = Instant::now();
        let outcome = batch
            .as_mut()
            .map(|batch| batch.recycle(&path, read.as_ref()));
        match outcome {
            Some(Outcome::Recycled(now)) => {
                note_fast(progress, began);
                fast.extend(put_back(&path, &now));
                continue;
            }
            // The bin's settings changed since: reported, so Arke asks after all.
            Some(Outcome::TooBig) => {
                too_big.push(path);
                continue;
            }
            Some(Outcome::Engine { .. }) => {
                if let Some(batch) = &mut batch {
                    batch.left_to_engine(&path, bytes);
                }
            }
            None => {}
        }
        // Cancelled while the fast path waited for the bin to be counted (#1163): this item stays
        // where it is too.
        if stop() {
            cancelled = true;
            break;
        }
        left.push(path);
    }
    if let Some(batch) = batch {
        batch.finish();
    }
    if !fast.is_empty() {
        progress.log.ran("fast recycle");
    }
    let rest = if cancelled {
        Ok(OpOutcome::Cancelled)
    } else if left.is_empty() {
        Ok(OpOutcome::Done)
    } else {
        let (result, undone) = engine(&left, false);
        undo = undo.and(undone);
        result
    };
    (
        and_then(first, with_too_big(rest, too_big)),
        with_fast(undo, fast),
    )
}

/// Counts an item the fast Recycle Bin took, begun at `began`. Not logged: the summary reads the
/// spread when the delete ends.
fn note_fast(progress: &OpProgress, began: Instant) {
    progress.log.files.record(began.elapsed());
    progress.done.fetch_add(1, Ordering::Relaxed);
}

/// Asks about the items of a delete of `total` that don't fit the bin, if there are any. `None`
/// when nothing is to be deleted; else the items left to report: none once the user was asked, all
/// of them when there is nobody to ask ([`OpProgress::ask_bin`]).
pub(super) fn ask_over(
    total: usize,
    over: Vec<PathBuf>,
    progress: &OpProgress,
) -> Option<Vec<PathBuf>> {
    if over.is_empty() {
        return Some(over);
    }
    let ask = progress.ask_bin.lock().clone();
    let Some(ask) = ask else {
        return Some(over);
    };
    match ask(BinQuestion { total, over }) {
        BinAnswer::All | BinAnswer::Fitting => Some(Vec::new()),
        BinAnswer::Cancel => None,
    }
}

/// Whether the user turned down Windows' question about `items`, or stopped it otherwise, going by
/// how the engine ended (`result`). When some items failed, the engine's "aborted" isn't in the
/// result any more: then an item that is still there without a failure of its own was turned down.
fn said_no(items: &[PathBuf], result: &Result<OpOutcome, PlatformError>) -> bool {
    match result {
        Ok(OpOutcome::Done) => false,
        Err(PlatformError::Items { failed }) => {
            use arke_core::path::{is_within, unverbatim, verbatim};
            let explained = |item: &Path| {
                failed
                    .iter()
                    .any(|failure| is_within(&unverbatim(&failure.path), item))
            };
            items
                .iter()
                .any(|item| !explained(item) && std::fs::symlink_metadata(verbatim(item)).is_ok())
        }
        Ok(OpOutcome::Cancelled) | Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use super::*;
    use crate::types::PutBack;

    /// A temp folder of `count` files of 100 bytes, deleted with the guard.
    fn files(count: usize) -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = crate::windows::long_tempdir("arke-test-recycle-");
        let paths = (0..count)
            .map(|i| {
                let path = dir.path().join(format!("f{i:02}.bin"));
                fs::write(&path, [0u8; 100]).unwrap();
                path
            })
            .collect();
        (dir, paths)
    }

    /// What the engine was asked to recycle, in order, with whether Windows could ask.
    type Calls = RefCell<Vec<(Vec<PathBuf>, bool)>>;

    /// An engine that notes what it is given and ends every time as `ends` says, moving nothing.
    fn noting<'a>(
        calls: &'a Calls,
        ends: impl Fn() -> Result<OpOutcome, PlatformError> + 'a,
    ) -> impl FnMut(&[PathBuf], bool) -> (Result<OpOutcome, PlatformError>, EngineUndo) + 'a {
        move |paths, asks| {
            calls.borrow_mut().push((paths.to_vec(), asks));
            (ends(), EngineUndo::Recorded(None))
        }
    }

    /// Progress whose question gets `answer`, and the questions it got.
    fn answering(answer: BinAnswer) -> (OpProgress, Arc<parking_lot::Mutex<Vec<BinQuestion>>>) {
        let progress = OpProgress::default();
        let asked = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let questions = Arc::clone(&asked);
        *progress.ask_bin.lock() = Some(Arc::new(move |question: BinQuestion| {
            questions.lock().push(question);
            answer
        }));
        (progress, asked)
    }

    /// #1132: 11 of 20 files don't fit. The question comes before anything moves, and after a no
    /// nothing has.
    #[test]
    fn a_no_leaves_every_item() {
        let (dir, paths) = files(20);
        let calls = Calls::default();
        let (progress, asked) = answering(BinAnswer::Cancel);
        let (result, undo) = recycle(
            &paths,
            &mut Limits::fixed(dir.path(), Some(950)),
            None,
            &progress,
            &mut noting(&calls, || Ok(OpOutcome::Done)),
        );
        assert!(matches!(result, Ok(OpOutcome::Cancelled)), "{result:?}");
        assert_eq!(undo, None);
        assert!(calls.borrow().is_empty(), "nothing went to the engine");
        assert!(paths.iter().all(|path| path.exists()));
        let question = BinQuestion {
            total: 20,
            over: paths[9..].to_vec(),
        };
        assert_eq!(question.fitting(), 9);
        assert_eq!(*asked.lock(), [question], "asked once, about all of them");
    }

    /// Any other answer recycles the nine that fit, all of them in one go with nothing for Windows
    /// to ask, and leaves the rest to whoever asked.
    #[test]
    fn a_yes_recycles_only_what_fits() {
        let (dir, paths) = files(20);
        for answer in [BinAnswer::All, BinAnswer::Fitting] {
            let calls = Calls::default();
            let (progress, asked) = answering(answer);
            let (result, _) = recycle(
                &paths,
                &mut Limits::fixed(dir.path(), Some(950)),
                None,
                &progress,
                &mut noting(&calls, || Ok(OpOutcome::Done)),
            );
            assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
            assert_eq!(calls.into_inner(), [(paths[..9].to_vec(), false)]);
            assert_eq!(asked.lock().len(), 1);
        }
    }

    /// With nobody to ask, what fits goes and the rest is reported; when everything fits, nobody
    /// is asked.
    #[test]
    fn without_anyone_to_ask_the_rest_is_reported() {
        let (dir, paths) = files(20);
        let calls = Calls::default();
        let (result, _) = recycle(
            &paths,
            &mut Limits::fixed(dir.path(), Some(950)),
            None,
            &OpProgress::default(),
            &mut noting(&calls, || Ok(OpOutcome::Done)),
        );
        let Err(PlatformError::Items { failed }) = result else {
            panic!("{result:?}");
        };
        assert!(failed.iter().all(|f| f.reason == FailReason::TooBigForBin));
        let reported: Vec<&PathBuf> = failed.iter().map(|f| &f.path).collect();
        assert_eq!(reported, paths[9..].iter().collect::<Vec<_>>());
        assert_eq!(calls.into_inner(), [(paths[..9].to_vec(), false)]);

        let calls = Calls::default();
        let (progress, asked) = answering(BinAnswer::Cancel);
        let (result, _) = recycle(
            &paths,
            &mut Limits::fixed(dir.path(), Some(2_000)),
            None,
            &progress,
            &mut noting(&calls, || Ok(OpOutcome::Done)),
        );
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert!(asked.lock().is_empty(), "everything fits");
        assert_eq!(calls.into_inner(), [(paths, false)]);
    }

    /// One item bigger than its bin is asked about the same, and stays after a no.
    #[test]
    fn one_item_that_doesnt_fit_is_asked_about() {
        let (dir, paths) = files(1);
        let calls = Calls::default();
        for (answer, ends) in [
            (BinAnswer::Cancel, OpOutcome::Cancelled),
            (BinAnswer::All, OpOutcome::Done),
        ] {
            let (progress, asked) = answering(answer);
            let (result, undo) = recycle(
                &paths,
                &mut Limits::fixed(dir.path(), Some(99)),
                None,
                &progress,
                &mut noting(&calls, || Ok(OpOutcome::Done)),
            );
            assert!(
                result.is_ok_and(|outcome| outcome == ends),
                "after {answer:?}"
            );
            assert_eq!(undo, None);
            let question = BinQuestion {
                total: 1,
                over: paths.clone(),
            };
            assert_eq!(*asked.lock(), [question]);
        }
        assert!(calls.borrow().is_empty());
        assert!(paths[0].exists());
    }

    /// A bin whose limit can't be read: all of it goes to Windows, which may ask.
    #[test]
    fn what_cant_be_weighed_is_windows_to_ask_about() {
        let (dir, paths) = files(3);
        let calls = Calls::default();
        let (progress, asked) = answering(BinAnswer::Cancel);
        let (result, _) = recycle(
            &paths,
            &mut Limits::fixed(dir.path(), None),
            None,
            &progress,
            &mut noting(&calls, || Ok(OpOutcome::Done)),
        );
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert_eq!(calls.into_inner(), [(paths, true)]);
        assert!(asked.lock().is_empty());
    }

    /// Windows' share goes first, and when the user turns it down nothing else goes: not when the
    /// engine says it was stopped, nor when it only reports another item's failure.
    #[test]
    fn a_no_to_windows_leaves_the_rest() {
        let (_dir, paths) = files(4);
        // As if the last two were on another drive, whose bin has room for them.
        let sorted = || Sorted {
            over: Vec::new(),
            windows: paths[..2].to_vec(),
            fits: paths[2..]
                .iter()
                .map(|path| Item {
                    path: path.clone(),
                    bytes: 100,
                    read: None,
                })
                .collect(),
        };
        let in_use = |paths: &[PathBuf]| {
            let failed = paths
                .iter()
                .map(|path| ItemFailure::new(path.clone(), FailReason::InUse, String::new()))
                .collect();
            Err(PlatformError::Items { failed })
        };
        let run = |ends: &dyn Fn() -> Result<OpOutcome, PlatformError>| {
            let calls = Calls::default();
            let progress = OpProgress::default();
            let (result, _) = recycle_sorted(sorted(), None, &progress, &mut noting(&calls, ends));
            (result, calls.into_inner())
        };
        let windows = (paths[..2].to_vec(), true);
        let rest = (paths[2..].to_vec(), false);

        let (result, calls) = run(&|| Ok(OpOutcome::Cancelled));
        assert!(matches!(result, Ok(OpOutcome::Cancelled)), "{result:?}");
        assert_eq!(calls, std::slice::from_ref(&windows));

        let (result, calls) = run(&|| in_use(&paths[..1]));
        assert!(
            matches!(&result, Err(PlatformError::Items { failed }) if failed.len() == 1),
            "{result:?}"
        );
        assert_eq!(
            calls,
            std::slice::from_ref(&windows),
            "the second was turned down"
        );

        // Each failed for a reason of its own: nobody said no.
        let (_, calls) = run(&|| in_use(&paths[..2]));
        assert_eq!(calls, [windows.clone(), rest.clone()]);

        let (result, calls) = run(&|| Ok(OpOutcome::Done));
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert_eq!(calls, [windows, rest]);
    }

    /// What Windows' share and the rest did is undone together.
    #[test]
    fn both_parts_are_undone_together() {
        let (_dir, paths) = files(2);
        let sorted = Sorted {
            over: Vec::new(),
            windows: paths[..1].to_vec(),
            fits: vec![Item {
                path: paths[1].clone(),
                bytes: 100,
                read: None,
            }],
        };
        let back = |path: &Path| PutBack {
            now: format!("bin of {}", path.display()),
            parent: path.parent().unwrap().to_path_buf(),
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
        };
        let (result, undo) = recycle_sorted(
            sorted,
            None,
            &OpProgress::default(),
            &mut |given: &[PathBuf], _: bool| {
                let items = given.iter().map(|path| back(path)).collect();
                (
                    Ok(OpOutcome::Done),
                    EngineUndo::Recorded(Some(Undo::PutBack(items))),
                )
            },
        );
        assert!(matches!(result, Ok(OpOutcome::Done)), "{result:?}");
        assert_eq!(
            undo,
            Some(Undo::PutBack(paths.iter().map(|p| back(p)).collect()))
        );
    }

    /// #2143: what a sync client lets nothing take out of its folder is reported as having no
    /// Recycle Bin, a folder once, whatever in it was refused, and nothing of it is deleted. Any
    /// other failure stays what it is.
    #[test]
    fn what_a_sync_client_keeps_has_no_recycle_bin() {
        let (dir, paths) = files(3);
        let folder = dir.path().join("photos");
        fs::create_dir(&folder).unwrap();
        let refused = |path: PathBuf, code: u32| {
            ItemFailure::new(path, FailReason::Other, "denied".into()).with_code(code)
        };
        let run = |paths: &[PathBuf], failed: Vec<ItemFailure>| {
            let failed = RefCell::new(Some(failed));
            let (result, _) = recycle(
                paths,
                &mut Limits::fixed(dir.path(), Some(2_000)),
                None,
                &OpProgress::default(),
                &mut |_: &[PathBuf], _: bool| {
                    let failed = failed.take().unwrap();
                    (
                        Err(PlatformError::Items { failed }),
                        EngineUndo::Recorded(None),
                    )
                },
            );
            let Err(PlatformError::Items { failed }) = result else {
                panic!("{result:?}");
            };
            failed
                .into_iter()
                .map(|f| (f.path, f.reason))
                .collect::<Vec<_>>()
        };
        for code in [395, 0x8007_018B] {
            assert_eq!(
                run(&paths[..1], vec![refused(paths[0].clone(), code)]),
                [(paths[0].clone(), FailReason::NoRecycleBin)]
            );
        }
        let all = [paths[0].clone(), paths[1].clone(), folder.clone()];
        assert_eq!(
            run(
                &all,
                vec![
                    refused(folder.join("a.jpg"), 395),
                    refused(paths[0].clone(), 32),
                    refused(folder.join("b.jpg"), 395),
                ]
            ),
            [
                (paths[0].clone(), FailReason::Other),
                (folder.clone(), FailReason::NoRecycleBin),
            ]
        );
        assert!(folder.exists() && paths.iter().all(|path| path.exists()));
    }

    /// Cancelled before or while the items are weighed: nothing is asked and nothing moves.
    #[test]
    fn a_cancel_while_weighing_moves_nothing() {
        let (dir, paths) = files(3);
        for count in [1, 3] {
            let calls = Calls::default();
            let (progress, asked) = answering(BinAnswer::All);
            progress.request_cancel();
            let (result, undo) = recycle(
                &paths[..count],
                &mut Limits::fixed(dir.path(), Some(50)),
                None,
                &progress,
                &mut noting(&calls, || Ok(OpOutcome::Done)),
            );
            assert!(matches!(result, Ok(OpOutcome::Cancelled)), "{result:?}");
            assert_eq!(undo, None);
            assert!(asked.lock().is_empty() && calls.borrow().is_empty());
        }
    }
}
