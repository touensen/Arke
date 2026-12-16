//! Remote items dragged to programs that only take files with a path (#1433).
//!
//! A drag of remote items hands over their contents as virtual files ([`super::remote_clip`]),
//! read from the server as the program reads them. Many programs (media players, text editors,
//! office suites) don't know those: they ask for paths, and turn the drag down without them. For
//! these the drag goes on with paths as well: where the items' copies will be in the download
//! cache. They are only downloaded once the button is let go there, with a card that shows how
//! far it is and can cancel it; the program waits for them meanwhile.
//!
//! Paths aren't offered from the start, since a program that knows both takes them first, and
//! would wait for a download it doesn't need. File Explorer never gets them.

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use arke_remote::RemoteError;
use windows::Win32::Foundation::{E_ABORT, E_FAIL, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, PostQuitMessage, QS_ALLINPUT, TranslateMessage, WM_QUIT,
};

use super::fileops::Over;
use crate::remote_shell::{DropCopy, RemoteItems};
use crate::shell::{OpOutcome, OpProgress, ShellError};

/// What a drag of remote items holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Offer {
    /// The items' contents, as virtual files.
    Contents,
    /// Their paths too, for the program of this top-level window, which turned the contents down.
    Paths { window: isize },
}

impl Offer {
    /// What to offer the window under the pointer now. `paths`: the items can be had as files.
    pub(super) const fn next(self, over: Over, paths: bool) -> Self {
        match self {
            Self::Contents if paths && !over.takes && !over.explorer => Self::Paths {
                window: over.window,
            },
            Self::Paths { window } if window == over.window => self,
            Self::Contents | Self::Paths { .. } => Self::Contents,
        }
    }
}

/// Where the copies are with being made.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    NotYet,
    Downloading,
    Made,
    Failed,
}

/// The items' copies in the download cache, for one drag.
pub(super) struct Copies {
    items: Arc<RemoteItems>,
    /// Hears of a download for the drop, to show it.
    told: flume::Sender<DropCopy>,
    /// The staging folder and the copies in it, once a program asked for paths.
    places: OnceCell<Option<(PathBuf, Vec<PathBuf>)>>,
    state: Cell<State>,
}

impl Copies {
    pub(super) fn new(items: Arc<RemoteItems>, told: flume::Sender<DropCopy>) -> Self {
        Self {
            items,
            told,
            places: OnceCell::new(),
            state: Cell::new(State::NotYet),
        }
    }

    /// The items' paths, whether there is anything there yet or not: programs look at the names
    /// while the pointer is over them.
    pub(super) fn paths(&self) -> windows::core::Result<&[PathBuf]> {
        self.places
            .get_or_init(|| self.items.drop_places())
            .as_ref()
            .map(|(_, paths)| paths.as_slice())
            .ok_or_else(|| E_FAIL.into())
    }

    /// Downloads the items to their paths, unless that is done. Drop only; UI thread, which keeps
    /// handling messages meanwhile (the window draws, and its Cancel works).
    pub(super) fn make(&self) -> windows::core::Result<()> {
        let paths = self.paths()?.to_vec();
        match self.state.get() {
            State::NotYet => {}
            State::Made => return Ok(()),
            // Asked again from a message handled while waiting below.
            State::Downloading => return Err(E_FAIL.into()),
            State::Failed => return Err(E_ABORT.into()),
        }
        self.state.set(State::Downloading);
        let progress = Arc::new(OpProgress::default());
        let _ = self.told.send(DropCopy::Started(Arc::clone(&progress)));
        let (tx, rx) = flume::bounded(1);
        let items = Arc::clone(&self.items);
        crate::platform::spawn_thread("remote-drop", move || {
            let _ = tx.send(items.download_for_drop(&paths, &progress));
        });
        let result = wait_handling_messages(&rx).unwrap_or(Err(RemoteError::Cancelled));
        let made = result.is_ok();
        self.state
            .set(if made { State::Made } else { State::Failed });
        let code = result.as_ref().err().map(super::remote_clip::hresult_of);
        let _ = self.told.send(DropCopy::Ended(match result {
            Ok(()) => Ok(OpOutcome::Done),
            Err(RemoteError::Cancelled) => Ok(OpOutcome::Cancelled),
            Err(err) => Err(ShellError::Remote(err)),
        }));
        code.map_or(Ok(()), |code| Err(code.into()))
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        // Kept for the program that has them; a later start of Arke deletes them
        // (`remote_shell::prune_cache`).
        if self.state.get() == State::Made {
            return;
        }
        if let Some(Some((dir, _))) = self.places.get()
            && let Err(err) = std::fs::remove_dir_all(dir)
        {
            log::debug!("staging folder {} not removed: {err}", dir.display());
        }
    }
}

/// The paths a drag offers: where they are, and whether it was let go.
pub(super) struct Paths {
    pub(super) copies: Rc<Copies>,
    pub(super) dropped: Rc<Cell<bool>>,
}

impl Paths {
    /// What a program asking for the paths gets: before the drop their names, at the drop files
    /// that are there.
    pub(super) fn answer(&self) -> windows::core::Result<Vec<PathBuf>> {
        if self.dropped.get() {
            self.copies.make()?;
        }
        Ok(self.copies.paths()?.to_vec())
    }
}

/// Waits for `rx` with this thread's messages handled, as the drag loop around it does. `None`:
/// the sender is gone, or Arke is quitting.
fn wait_handling_messages<T>(rx: &flume::Receiver<T>) -> Option<T> {
    /// How long before looking at `rx` again when no message comes.
    const TICK_MS: u32 = 30;
    // The drag runs inside a task of the app's: the card is made and kept up by others.
    gpui_windows::run_tasks_in_nested_loop();
    loop {
        match rx.try_recv() {
            Ok(value) => return Some(value),
            Err(flume::TryRecvError::Disconnected) => return None,
            Err(flume::TryRecvError::Empty) => {}
        }
        // SAFETY: no handles to wait for, only this thread's messages.
        unsafe { MsgWaitForMultipleObjectsEx(None, TICK_MS, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        let mut msg = MSG::default();
        // SAFETY: a valid out pointer; takes this thread's messages only.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                let WPARAM(code) = msg.wParam;
                // SAFETY: plain call; the app's own loop sees it once the drag is over.
                unsafe { PostQuitMessage(i32::try_from(code).unwrap_or(0)) };
                return None;
            }
            // SAFETY: the message just taken.
            let _ = unsafe { TranslateMessage(&raw const msg) };
            // SAFETY: the message just taken.
            unsafe { DispatchMessageW(&raw const msg) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn over(window: isize, takes: bool) -> Over {
        Over {
            window,
            explorer: false,
            takes,
        }
    }

    /// Paths are offered to a program that turns the contents down, as long as the pointer is
    /// over its window, and to nobody else.
    #[test]
    fn paths_go_to_programs_that_refuse_the_contents() {
        let start = Offer::Contents;
        assert_eq!(start.next(over(1, true), true), start, "it takes them");
        let paths = start.next(over(1, false), true);
        assert_eq!(paths, Offer::Paths { window: 1 });
        // Other parts of its window, whatever they answer, and back.
        assert_eq!(paths.next(over(1, true), true), paths);
        assert_eq!(paths.next(over(1, false), true), paths);
        // Another window starts over with the contents, which it may take.
        assert_eq!(paths.next(over(2, true), true), start);
        assert_eq!(paths.next(over(2, false), true), start);
        // File Explorer takes contents; its title bar takes nothing.
        let explorer = Over {
            explorer: true,
            ..over(3, false)
        };
        assert_eq!(start.next(explorer, true), start);
        assert_eq!(start.next(over(1, false), false), start, "too big");
    }
}
