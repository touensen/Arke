// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "More options": reads the Windows context menu, including third-party shell extensions,
//! so Arke can draw it itself.
//!
//! Runs only inside the menu host (`arke.exe --shell-host`, see `shell_host.rs`), because
//! reading the menu loads extensions that must stay out of Arke's process. The menu is built
//! with `IContextMenu::QueryContextMenu` but never shown; each item's text, icon, submenu and
//! state is read and sent back. A chosen item is run with `InvokeCommand` on the same
//! `IContextMenu`.
//!
//! Everything runs on one long-lived STA thread that keeps pumping messages: some extensions
//! continue via messages after `InvokeCommand` returns (e.g. Send to > Compressed folder) and
//! break if the thread exits.
//!
//! A submenu still empty once asked to fill itself is sent empty with a number ([`Lazy`]) and
//! filled when the user opens it ([`fill_submenu`]), the way File Explorer's menu asks for it on
//! opening; the read doesn't wait for it.
//!
//! Only one menu (`Session`) is kept at a time; it is released on the next query, after
//! invoking, or when the menu closes without a choice.
//!
//! A single extension's menu ([`query_handler`], see `windows/menu_parts.rs`) gets a thread of its
//! own, with the same loop, so several load at once. It keeps that thread until it is released or
//! invoked:
//! - released, the thread waits for the next menu to read ([`IDLE`]), its COM apartment and its
//!   windows with it. Making a window holds a lock of the whole system, and on some computers
//!   takes many ms: a dozen threads making theirs at each right click held up every program
//!   (#2436). A thread is only there once it has let go of its menu, so one whose extension hangs
//!   is out of use alone;
//! - invoked, it stays for that command, for extensions that go on through messages or call back
//!   into it from threads of their own, until the process exits (#1877).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WAIT_FAILED, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, HBITMAP};
use windows::Win32::System::Com::{
    APTTYPE, APTTYPE_MAINSTA, APTTYPE_STA, APTTYPEQUALIFIER, CLSCTX_INPROC_SERVER, CLSIDFromString,
    CoCreateInstance, CoGetApartmentType, IDataObject,
};
use windows::Win32::System::Ole::{
    IObjectWithSite, OleFlushClipboard, OleInitialize, OleUninitialize,
};
use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegOpenKeyExW};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO,
    CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, ILFindLastID,
    ILFree, IShellExtInit, IShellFolder, IShellItemArray, SHBindToParent,
    SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetMenuItemCount, GetMenuItemInfoW, HMENU, IsMenu, IsWindow, MENUITEMINFOW, MFS_CHECKED,
    MFS_DEFAULT, MFS_DISABLED, MFT_BITMAP, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_BITMAP,
    MIIM_CHECKMARKS, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, MSG,
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    RegisterClassW, SW_SHOWNORMAL, TranslateMessage, WINDOW_EX_STYLE, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WNDCLASSW, WS_POPUP,
};
use windows::core::{Interface, Owned, PCSTR, PCWSTR, PSTR, PWSTR, w};

use crate::error::PlatformError;
use crate::menu_handler::{HandlerKind, MenuHandler};
use crate::types::Access;
use crate::types::WindowRef;
use crate::types::{ShellMenu, ShellMenuEntry, tidy_separators};
use crate::windows::fileops::is_cancel;
use crate::windows::viewsite;
use arke_core::wide;

/// Registry and packaged-app commands read on their own (#278).
mod one;
mod stuck;
mod timing;

pub use stuck::{StuckRead, whole_read_stuck};
pub use timing::{OpenContext, open_context, set_open_context};

const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
/// Submenu depth and total item limits; some extensions add very long lists.
const MAX_DEPTH: usize = 4;
const MAX_ITEMS: usize = 400;
/// Retries, 30 ms apart, while a submenu is still being filled.
const INIT_TRIES: u32 = 50;
/// Retries for a submenu filled as it opens that still has no items at all, not even a
/// placeholder: about 300 ms, since a command picked meanwhile waits behind it.
const EMPTY_TRIES: u32 = 10;
/// A submenu that took at least this long to fill when asked is named in [`ReadTiming`] (#726).
const SLOW_SUBMENU: Duration = Duration::from_millis(100);

/// How long a whole menu's read took, and where, so a slow one can be named in the log (#726).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ReadTiming {
    /// The whole read, in ms.
    pub read_ms: u64,
    /// `QueryContextMenu`: the extensions loading and adding their items, in ms.
    pub add_ms: u64,
    /// Submenus that took [`SLOW_SUBMENU`] or more to fill when asked (label, ms), in menu order.
    pub submenus: Vec<(String, u64)>,
}

/// `d` in whole ms.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

enum Request {
    Query {
        paths: Vec<PathBuf>,
        background: bool,
        extended: bool,
        /// Labels of submenus left to fill right after the menu is in, not asked to fill now
        /// ([`Reader::defer`]).
        defer: Vec<String>,
        done: flume::Sender<Result<(ShellMenu, ReadTiming), PlatformError>>,
    },
    /// The menu of `path`, read so its extensions are loaded, and let go of at once ([`warm`]).
    Warm {
        path: PathBuf,
        background: bool,
        done: flume::Sender<Result<ShellMenu, PlatformError>>,
    },
    /// One extension's menu (on a thread of its own).
    QueryHandler {
        paths: Vec<PathBuf>,
        background: bool,
        extended: bool,
        handler: MenuHandler,
        done: flume::Sender<Result<ShellMenu, PlatformError>>,
    },
    /// One drag-and-drop handler's menu for `paths` dropped on `folder` (on a thread of its own).
    QueryDrop {
        paths: Vec<PathBuf>,
        folder: PathBuf,
        handler: MenuHandler,
        done: flume::Sender<Result<ShellMenu, PlatformError>>,
    },
    Invoke {
        session: u64,
        id: u32,
        /// Physical pixels in the Arke window's client area.
        client_point: (i32, i32),
        owner: Option<WindowRef>,
        done: flume::Sender<Result<(), PlatformError>>,
    },
    Release(u64),
    /// Release a single extension's menu, `thread` being the thread asked: it goes to [`IDLE`]
    /// once the menu is gone.
    Retire {
        session: u64,
        thread: MenuThread,
    },
    /// Holds the thread up until the other end is let go of, as an extension that hangs does.
    #[cfg(test)]
    Hang(flume::Receiver<()>),
    /// A submenu that was empty when the menu was read ([`Lazy`]): fill it now and read it.
    FillSubmenu {
        session: u64,
        index: u32,
        done: flume::Sender<Result<Vec<ShellMenuEntry>, PlatformError>>,
    },
    /// Process is exiting: hand clipboard data set by extensions (e.g. Copy) to the system.
    FlushClipboard(flume::Sender<()>),
}

/// A submenu still empty when the menu was read. An extension may fill its submenu only when it
/// is really opened, so it is kept and asked again when the user opens it in Arke
/// ([`fill_submenu`]), the way File Explorer's menu asks for it on opening.
#[derive(Clone, Copy)]
struct Lazy {
    hmenu: HMENU,
    /// Position in its parent, for `WM_INITMENUPOPUP`.
    pos: u32,
    depth: usize,
}

/// A menu waiting for a choice. Frees the HMENU and PIDLs on drop.
struct Session {
    id: u64,
    menu: IContextMenu,
    hmenu: HMENU,
    owner: HWND,
    pidls: Pidls,
    /// The folder the menu is for (the folder itself for its background, else the items'
    /// folder), NUL-terminated: passed when invoking, like File Explorer does. A command
    /// registered only for folder backgrounds (`Directory\Background\shell`, e.g. Everything's
    /// "Search Everything...") fails without it, as if nothing could open the folder (#184).
    directory: Vec<u16>,
    /// Submenus to fill when opened, by the index sent with the menu.
    lazy: Vec<Lazy>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // The stand-in view given to an empty-space menu (`set_background_site`) goes first, as
        // File Explorer takes its site back before letting go of a menu.
        if let Ok(with_site) = self.menu.cast::<IObjectWithSite>() {
            // Ignored: the menu is let go of either way.
            // SAFETY: plain COM call on the thread that made the menu.
            let _ = unsafe { with_site.SetSite(None) };
        }
        // Ignored: it fails only for a menu that is already gone; there is nothing else to free.
        // SAFETY: hmenu was created by CreatePopupMenu and not yet destroyed.
        let _ = unsafe { DestroyMenu(self.hmenu) };
    }
}

thread_local! {
    /// Current menu; menu messages (WM_INITMENUPOPUP etc.) are forwarded to it.
    static CURRENT: RefCell<Option<Session>> = const { RefCell::new(None) };
    /// This menu thread's requests: its queue, and the ones taken off it but not handled yet.
    static INBOX: RefCell<Inbox> = RefCell::new(Inbox::default());
}

/// Requests waiting on a menu thread. Fills of submenus (`FillSubmenu`) go last: the pointer may
/// open several in a row, each taking a while, and the command the user then picks (or closing
/// the menu) shouldn't wait behind them.
#[derive(Default)]
struct Inbox {
    rx: Option<flume::Receiver<Request>>,
    waiting: std::collections::VecDeque<Request>,
}

/// What the menu thread does next.
enum Next {
    Handle(Request),
    /// Nothing to do: wait for a request or a message.
    Idle,
    /// The queue was dropped: the thread is done.
    Gone,
}

impl Inbox {
    /// Takes everything sent so far; whether the senders are gone.
    fn collect(&mut self) -> bool {
        let Some(rx) = self.rx.as_ref() else {
            return true;
        };
        loop {
            match rx.try_recv() {
                Ok(request) => self.waiting.push_back(request),
                Err(flume::TryRecvError::Empty) => return false,
                Err(flume::TryRecvError::Disconnected) => return true,
            }
        }
    }

    fn next(&mut self) -> Next {
        let gone = self.collect();
        match take_next(&mut self.waiting) {
            Some(request) => Next::Handle(request),
            None if gone => Next::Gone,
            None => Next::Idle,
        }
    }

    /// Whether a request other than a fill is waiting (a fill under way then stops waiting for
    /// its extension).
    fn urgent(&mut self) -> bool {
        self.collect();
        self.waiting.iter().any(|r| !r.is_fill())
    }
}

/// The request to handle next: the oldest one that isn't a fill, else the oldest fill.
fn take_next(waiting: &mut std::collections::VecDeque<Request>) -> Option<Request> {
    let at = waiting.iter().position(|r| !r.is_fill()).unwrap_or(0);
    waiting.remove(at)
}

impl Request {
    const fn is_fill(&self) -> bool {
        matches!(self, Self::FillSubmenu { .. })
    }
}

/// Whether this menu thread has a request waiting that a fill should give way to.
fn urgent_waiting() -> bool {
    INBOX.with(|inbox| inbox.try_borrow_mut().is_ok_and(|mut inbox| inbox.urgent()))
}

/// The menu thread's request queue, and the event that wakes it for each request.
#[derive(Clone)]
struct MenuThread {
    tx: flume::Sender<Request>,
    /// Auto-reset event, set after every request. The thread sleeps on it and on its message
    /// queue together, so it wakes only when there is something to do. Shared with the thread,
    /// which may end before the `SetEvent` that follows the last request: the event is closed
    /// only once both sides are done with it.
    wake: Arc<WakeEvent>,
}

/// A menu thread's wake event, closed on drop.
struct WakeEvent(Owned<HANDLE>);

// SAFETY: an event handle may be set, waited on and closed from any thread.
unsafe impl Send for WakeEvent {}
// SAFETY: as above; setting and waiting need no exclusive access.
unsafe impl Sync for WakeEvent {}

impl MenuThread {
    fn send(&self, request: Request) -> Result<(), PlatformError> {
        self.tx
            .send(request)
            .map_err(|_hung_up| PlatformError::MenuThreadGone)?;
        // SAFETY: the event lives as long as `self.wake`, which this holds.
        let woken = unsafe { SetEvent(*self.wake.0) };
        // Logged: the thread then sleeps on until a message comes, and the request waits.
        if let Err(err) = woken {
            log::warn!("cannot wake the menu thread: {err}");
        }
        Ok(())
    }
}

impl MenuThread {
    /// Starts a menu thread. It ends once nothing can ask anything of it, unless a command ran on
    /// it ([`run`]).
    fn spawn(name: &str) -> Option<Self> {
        // SAFETY: an unnamed auto-reset event.
        let wake = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.ok()?;
        // SAFETY: CreateEventW returned a new handle that only this holds; closed when the
        // thread and the sender side have both let go of it.
        let wake = Arc::new(WakeEvent(unsafe { Owned::new(wake) }));
        let (tx, rx) = flume::unbounded::<Request>();
        let thread_wake = Arc::clone(&wake);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || run(&rx, &thread_wake))
            .ok()?;
        Some(Self { tx, wake })
    }

    /// A thread for a single extension's menu: one that waits for its next, else a new one. So
    /// there are as many as menus were ever held at the same time.
    fn for_part() -> Option<Self> {
        // In a statement of its own: the list isn't locked while a thread starts.
        let idle = IDLE.lock().pop();
        idle.or_else(|| Self::spawn("shell-menu-part"))
    }

    /// Lets go of its menu `session`, without waiting, and has it wait for the next.
    fn retire(self, session: u64) {
        let to = self.clone();
        // Ignored: it fails only when the thread is gone, and its menu with it.
        let _ = to.send(Request::Retire {
            session,
            thread: self,
        });
    }
}

/// The thread whole menus are read on; none before the first one is asked for.
static MAIN: parking_lot::Mutex<Option<MenuThread>> = parking_lot::Mutex::new(None);

fn menu_thread() -> Option<MenuThread> {
    let mut main = MAIN.lock();
    if main.is_none() {
        *main = MenuThread::spawn("shell-menu");
    }
    main.clone()
}

/// Starts reading the menu of `path` (or of its empty space, when it is a folder), so that its
/// extensions are loaded; it can't be picked from, as it is let go of once it is read. What it had
/// comes on the channel. One that isn't waited for any more is left with [`leave_warming`].
pub fn warm(
    path: &Path,
    background: bool,
) -> Result<flume::Receiver<Result<ShellMenu, PlatformError>>, PlatformError> {
    let thread = menu_thread().ok_or(PlatformError::MenuThreadStart)?;
    let (done, result) = flume::bounded(1);
    thread.send(Request::Warm {
        path: path.to_path_buf(),
        background,
        done,
    })?;
    Ok(result)
}

/// What [`warm`] reads now goes on where it is, for as long as its extensions take, and the next
/// menu gets a new thread instead of waiting behind it (#2394).
pub fn leave_warming() {
    let Some(left) = MAIN.lock().take() else {
        return;
    };
    let wake = Arc::clone(&left.wake);
    // The thread ends once it is done, as nothing can ask it for anything any more.
    drop(left);
    // It may be done already and asleep. Ignored: then it stays asleep, which harms nothing.
    // SAFETY: the event lives as long as `wake`.
    let _ = unsafe { SetEvent(*wake.0) };
}

/// A single extension's menu, waiting on its own thread.
struct Part {
    session: u64,
    /// Arke's menu it belongs to; a newer one releases it.
    group: u64,
    thread: MenuThread,
}

static PARTS: parking_lot::Mutex<Vec<Part>> = parking_lot::Mutex::new(Vec::new());
/// Threads that let go of the single extension's menu they held, for the next ones. Each puts
/// itself here when it has ([`Request::Retire`]).
static IDLE: parking_lot::Mutex<Vec<MenuThread>> = parking_lot::Mutex::new(Vec::new());
/// Newest menu that asked for single extensions.
static LATEST_GROUP: AtomicU64 = AtomicU64::new(0);

/// Reads one extension's menu for `paths` on a thread of its own, so several load at once.
/// `group` is Arke's menu asking; the parts of older menus are released. Blocks, so call from a
/// background thread.
pub fn query_handler(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    handler: &MenuHandler,
    group: u64,
) -> Result<ShellMenu, PlatformError> {
    LATEST_GROUP.fetch_max(group, Ordering::Relaxed);
    release_parts_before(group);
    let (done, result) = flume::bounded(1);
    let request = Request::QueryHandler {
        paths: paths.to_vec(),
        background,
        extended,
        handler: handler.clone(),
        done,
    };
    read_part(request, &result, group)
}

/// Reads the menu drag-and-drop handler `handler` (`menu_parts::drop_handlers`) adds for `paths`
/// let go on `folder`, on a thread of its own, as File Explorer reads it for a drop there with the
/// right button: an archiver's "Extract here", a link tool's "Drop as hardlink". Its items run in
/// the folder like any other menu's ([`invoke`]). `group` is Arke's menu asking, as for
/// [`query_handler`]. Blocks, so call from a background thread.
pub fn query_drop_handler(
    paths: &[PathBuf],
    folder: &Path,
    handler: &MenuHandler,
    group: u64,
) -> Result<ShellMenu, PlatformError> {
    LATEST_GROUP.fetch_max(group, Ordering::Relaxed);
    release_parts_before(group);
    let (done, result) = flume::bounded(1);
    let request = Request::QueryDrop {
        paths: paths.to_vec(),
        folder: folder.to_path_buf(),
        handler: handler.clone(),
        done,
    };
    read_part(request, &result, group)
}

/// Sends `request` (a part's menu, answering on `result`) to a menu thread of its own, and keeps
/// that thread for the menu while Arke's menu `group` is the newest.
fn read_part(
    request: Request,
    result: &flume::Receiver<Result<ShellMenu, PlatformError>>,
    group: u64,
) -> Result<ShellMenu, PlatformError> {
    let thread = MenuThread::for_part().ok_or(PlatformError::MenuThreadStart)?;
    thread.send(request)?;
    let menu = result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?;
    match menu {
        Ok(menu) if LATEST_GROUP.load(Ordering::Relaxed) <= group => {
            PARTS.lock().push(Part {
                session: menu.session,
                group,
                thread,
            });
            Ok(menu)
        }
        other => {
            // Failed, or Arke has moved on to another menu meanwhile.
            thread.retire(other.as_ref().map_or(0, |menu| menu.session));
            other.and(Err(PlatformError::MenuExpired))
        }
    }
}

/// Reads "Send to" once for `path`, so its label, targets and icons are known before the first
/// menu asks (the first read in a process takes about 0.3 s, later ones a few ms).
pub fn warm_send_to(path: &Path) {
    if let Ok(menu) = query_handler(
        &[path.to_path_buf()],
        false,
        false,
        &MenuHandler::send_to(),
        0,
    ) && let Some(part) = take_part(menu.session)
    {
        part.thread.retire(part.session);
    }
}

fn release_parts_before(group: u64) {
    let old: Vec<Part> = {
        let mut parts = PARTS.lock();
        let (old, keep) = std::mem::take(&mut *parts)
            .into_iter()
            .partition(|p| p.group < group);
        *parts = keep;
        old
    };
    for part in old {
        part.thread.retire(part.session);
    }
}

/// The thread holding single-extension menu `session`, taken out of the list.
fn take_part(session: u64) -> Option<Part> {
    let mut parts = PARTS.lock();
    let at = parts.iter().position(|p| p.session == session)?;
    Some(parts.remove(at))
}

/// Reads the context menu for `paths`. Blocks on the STA thread, so call from a background thread.
pub fn query(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
) -> Result<ShellMenu, PlatformError> {
    query_timed(paths, background, extended, &[]).map(|(menu, _)| menu)
}

/// [`query`], and how long the read took and where. Submenus labelled as in `defer` are not asked
/// to fill while the menu is read: they come empty and are filled right after it
/// ([`ShellMenu::filling`]), as one still filling is. The menu host passes the ones that took a
/// while before (#726). Blocks on the STA thread, so call from a background thread.
pub fn query_timed(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    defer: &[String],
) -> Result<(ShellMenu, ReadTiming), PlatformError> {
    let thread = menu_thread().ok_or(PlatformError::MenuThreadStart)?;
    let (done, result) = flume::bounded(1);
    thread.send(Request::Query {
        paths: paths.to_vec(),
        background,
        extended,
        defer: defer.to_vec(),
        done,
    })?;
    result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?
}

/// Invokes a menu item. Commands may open windows or run long, so call from a background thread.
pub fn invoke(
    session: u64,
    id: u32,
    client_point: (i32, i32),
    owner: Option<WindowRef>,
) -> Result<(), PlatformError> {
    let part = take_part(session);
    let thread = match &part {
        Some(part) => part.thread.clone(),
        None => menu_thread().ok_or(PlatformError::MenuThreadStart)?,
    };
    let (done, result) = flume::bounded(1);
    thread.send(Request::Invoke {
        session,
        id,
        client_point,
        owner,
        done,
    })?;
    let ran = result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?;
    // Which thread ran it, and how, for a command that seemed to do nothing (#1877). A single
    // extension's thread stays once it is let go of here (`Lifetime`).
    let on = if part.is_some() {
        "its own thread"
    } else {
        "the menu thread"
    };
    match &ran {
        Ok(()) => log::info!("menu command {id} of menu {session} ran on {on}"),
        Err(e) => log::info!("menu command {id} of menu {session} failed on {on}: {e}"),
    }
    ran
}

/// Fills and reads submenu `index` of menu `session`, one that was empty when the menu was read
/// (`ShellMenuEntry::Submenu::lazy`). Its items run like the rest of the menu's. Blocks on the
/// thread holding the menu, so call from a background thread.
pub fn fill_submenu(session: u64, index: u32) -> Result<Vec<ShellMenuEntry>, PlatformError> {
    let (done, result) = flume::bounded(1);
    let request = Request::FillSubmenu {
        session,
        index,
        done,
    };
    let unsent = {
        let parts = PARTS.lock();
        // Sent while the list is locked: a part is released by taking it out of the list first,
        // so this gets there before the thread is told to let go of the menu.
        if let Some(part) = parts.iter().find(|p| p.session == session) {
            part.thread.send(request)?;
            None
        } else {
            Some(request)
        }
    };
    if let Some(request) = unsent {
        menu_thread()
            .ok_or(PlatformError::MenuThreadStart)?
            .send(request)?;
    }
    result
        .recv()
        .map_err(|_hung_up| PlatformError::MenuThreadNoReply)?
}

/// Releases a menu without waiting.
pub fn release(session: u64) {
    if let Some(part) = take_part(session) {
        part.thread.retire(session);
    } else if let Some(thread) = menu_thread() {
        let _ = thread.send(Request::Release(session));
    }
}

fn run(rx: &flume::Receiver<Request>, wake: &WakeEvent) {
    // OleInitialize rather than CoInitialize: Copy/Cut commands use the OLE clipboard.
    // SAFETY: per-thread init, paired with OleUninitialize via OleGuard.
    if unsafe { OleInitialize(None) }.is_err() {
        return;
    }
    let _ole = OleGuard;
    let Some(window) = create_owner_window() else {
        return;
    };
    let wake = *wake.0;
    INBOX.with(|inbox| inbox.borrow_mut().rx = Some(rx.clone()));
    let mut lifetime = Lifetime { ran: false };
    // Whether a failed wait was logged already (once per thread is enough).
    let mut wait_failed = false;
    loop {
        #[cfg(test)]
        WAKES.fetch_add(1, Ordering::Relaxed);
        pump_messages();
        loop {
            // Not borrowed while handling: a fill looks at the inbox while it waits.
            let next = INBOX.with(|inbox| inbox.borrow_mut().next());
            match next {
                Next::Handle(Request::Retire { session, thread }) => {
                    let_go_of(session);
                    if !lifetime.ran && can_read_again(window) {
                        IDLE.lock().push(thread);
                    }
                }
                Next::Handle(request) => {
                    lifetime.note(&request);
                    handle(request, window);
                }
                Next::Idle => break,
                Next::Gone if lifetime.ran => {
                    log::info!(
                        "{}: a command ran here; the thread stays, pumping messages, until the \
                         process exits (#1877)",
                        std::thread::current().name().unwrap_or("menu thread")
                    );
                    crate::windows::shell_drop::pump_forever();
                    return;
                }
                Next::Gone => return,
            }
            pump_messages();
        }
        // Sleep until a request is sent or a message arrives (extensions may go on through
        // messages after a command), with no timeout. A request sent after the queue was found
        // empty has already set the event, so the wait returns at once. Whatever ended the wait,
        // the loop looks at the requests and the messages again.
        // SAFETY: `wake` is a valid event handle while this thread runs (it holds a share).
        let waited = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[wake]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if waited == WAIT_FAILED {
            // A wait that fails returns at once, so going straight back to it would spin. The
            // thread looks every 30 ms instead, which keeps requests answered and messages
            // pumped.
            if !wait_failed {
                wait_failed = true;
                log::warn!(
                    "menu thread: waiting failed, polling instead: {}",
                    windows::core::Error::from_thread()
                );
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

/// When a menu thread ends: once nothing can be asked of it anymore, unless a command ran on it.
/// Then it stays, with its apartment up and pumping messages, until the process exits. A command
/// often goes on after it returns: a "Send to" target given the items on a drop (a program's
/// shortcut, "Mail recipient", "Bluetooth device") reads them from another thread, through this
/// one, and a thread that had ended took them away from it, so nothing happened (#1877). It reads
/// no other extension's menu either, which would hold the command up.
#[derive(Clone, Copy, Debug)]
struct Lifetime {
    /// A command ran on this thread.
    ran: bool,
}

impl Lifetime {
    /// Notes `request`, about to be handled.
    const fn note(&mut self, request: &Request) {
        if matches!(request, Request::Invoke { .. }) {
            self.ran = true;
        }
    }
}

/// Lets go of menu `session`, if it is still this thread's.
fn let_go_of(session: u64) {
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().is_some_and(|s| s.id == session) {
            *c = None;
        }
    });
}

/// Whether this thread is as it was for the next extension's menu: `window` still there, and COM
/// up in its single-threaded apartment. An extension that took one of them away would fail every
/// menu read here after its own.
fn can_read_again(window: HWND) -> bool {
    let (mut kind, mut qualifier) = (APTTYPE::default(), APTTYPEQUALIFIER::default());
    // Which one, not only whether: a thread without an apartment of its own counts as in the
    // multithreaded one while the process has that.
    // SAFETY: both outputs are valid.
    let up = unsafe { CoGetApartmentType(&raw mut kind, &raw mut qualifier) }.is_ok()
        && [APTTYPE_STA, APTTYPE_MAINSTA].contains(&kind);
    // SAFETY: a plain query, which a window that is gone answers with no.
    up && unsafe { IsWindow(Some(window)) }.as_bool()
}

fn handle(request: Request, window: HWND) {
    match request {
        Request::Query {
            paths,
            background,
            extended,
            defer,
            done,
        } => {
            CURRENT.with(|c| c.borrow_mut().take());
            stuck::begin();
            stuck::stall_for_testing(&paths);
            let built = build(&paths, background, extended, &defer, window);
            stuck::end();
            let _ = done.send(built);
        }
        Request::Warm {
            path,
            background,
            done,
        } => {
            CURRENT.with(|c| c.borrow_mut().take());
            let paths = [path];
            stuck::stall_for_testing(&paths);
            let read = build(&paths, background, false, &[], window);
            CURRENT.with(|c| c.borrow_mut().take());
            let _ = done.send(read.map(|(menu, _)| menu));
        }
        Request::QueryHandler {
            paths,
            background,
            extended,
            handler,
            done,
        } => {
            CURRENT.with(|c| c.borrow_mut().take());
            let _ = done.send(build_handler(
                &paths, background, extended, &handler, window,
            ));
        }
        Request::QueryDrop {
            paths,
            folder,
            handler,
            done,
        } => {
            CURRENT.with(|c| c.borrow_mut().take());
            let _ = done.send(build_drop_handler(&paths, &folder, &handler, window));
        }
        Request::Invoke {
            session,
            id,
            client_point,
            owner,
            done,
        } => {
            let current = CURRENT.with(|c| c.borrow_mut().take());
            let result = match &current {
                Some(s) if s.id == session => invoke_in(s, id, client_point, owner),
                _ => Err(PlatformError::MenuExpired),
            };
            let _ = done.send(result);
            // Let go of after the answer: an extension that crashes as it is released doesn't
            // make a command that ran look failed (#949).
            drop(current);
        }
        Request::FillSubmenu {
            session,
            index,
            done,
        } => {
            let _ = done.send(fill_lazy(session, index));
        }
        Request::FlushClipboard(done) => {
            // Ignored: it fails when this thread set no clipboard data, which leaves nothing to
            // hand over.
            // SAFETY: plain OLE call; it errors harmlessly if this thread set no clipboard data.
            let _ = unsafe { OleFlushClipboard() };
            let _ = done.send(());
        }
        // A part's is retired by its thread's loop (`run`), which knows whether a command ran.
        Request::Release(session) | Request::Retire { session, .. } => let_go_of(session),
        #[cfg(test)]
        Request::Hang(until) => {
            let _ = until.recv();
        }
    }
}

/// Turns of the menu thread's loop (tests check it sleeps while nothing is asked).
#[cfg(test)]
static WAKES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct OleGuard;

impl Drop for OleGuard {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful OleInitialize at the start of run.
        unsafe { OleUninitialize() };
    }
}

/// Call before the process exits so clipboard data set by extensions survives it.
pub fn flush_clipboard() {
    if let Some(thread) = menu_thread() {
        let (done, wait) = flume::bounded(1);
        if thread.send(Request::FlushClipboard(done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_secs(5));
        }
    }
}

fn pump_messages() {
    let mut msg = MSG::default();
    // SAFETY: standard message loop; msg is a valid output buffer.
    while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        // Ignored: the answer says whether a character message was made, not an error.
        // SAFETY: msg came from PeekMessageW.
        let _ = unsafe { TranslateMessage(&raw const msg) };
        // SAFETY: as above.
        unsafe { DispatchMessageW(&raw const msg) };
    }
}

/// Forwards menu messages to `IContextMenu3`/`IContextMenu2`; some extensions fill
/// submenus this way.
fn forward_menu_msg(
    menu: &IContextMenu,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if let Ok(menu3) = menu.cast::<IContextMenu3>() {
        let mut result = LRESULT(0);
        // SAFETY: menu3 is a valid interface on this thread; result is a valid out pointer.
        return unsafe { menu3.HandleMenuMsg2(msg, wparam, lparam, Some(&raw mut result)) }
            .ok()
            .map(|()| result);
    }
    let menu2 = menu.cast::<IContextMenu2>().ok()?;
    // SAFETY: menu2 is a valid interface on this thread.
    unsafe { menu2.HandleMenuMsg(msg, wparam, lparam) }
        .ok()
        .map(|()| LRESULT(0))
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if matches!(
        msg,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        let handled = CURRENT.with(|current| {
            let current = current.try_borrow().ok()?;
            forward_menu_msg(&current.as_ref()?.menu, msg, wparam, lparam)
        });
        if let Some(result) = handled {
            return result;
        }
    }
    // SAFETY: default handling for everything else, with the arguments we received.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Owner windows made, one for each menu thread.
#[cfg(test)]
static WINDOWS_MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Hidden zero-size owner window for extensions; only receives messages.
fn create_owner_window() -> Option<HWND> {
    #[cfg(test)]
    WINDOWS_MADE.fetch_add(1, Ordering::Relaxed);
    let class = w!("ArkeShellMenuOwner");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        lpszClassName: class,
        ..Default::default()
    };
    // Ignored: the next menu thread finds the class registered already, and CreateWindowExW
    // below fails for any real problem.
    // SAFETY: wc outlives the call; the class name is static.
    unsafe { RegisterClassW(&raw const wc) };
    // SAFETY: the class is registered; the window belongs to this thread.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .ok()
}

/// Owned PIDLs, freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Drop for Pidls {
    fn drop(&mut self) {
        for &pidl in &self.0 {
            // SAFETY: each pidl was allocated by SHParseDisplayName and not yet freed.
            unsafe { ILFree(Some(pidl.cast_const())) };
        }
    }
}

impl Pidls {
    /// The items as one array, which keeps lists of its own.
    fn items(&self) -> windows::core::Result<IShellItemArray> {
        let ids: Vec<*const ITEMIDLIST> = self.0.iter().map(|p| p.cast_const()).collect();
        // SAFETY: the lists are valid absolute ones, owned by `self` for the call.
        unsafe { SHCreateShellItemArrayFromIDLists(&ids) }
    }
}

/// Session ids, shared by whole menus and single extensions' menus.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

fn parse_pidls(paths: &[PathBuf]) -> Result<Pidls, PlatformError> {
    let mut pidls = Pidls(Vec::new());
    for path in paths {
        let w = wide(path.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: w is NUL-terminated; pidl is a valid out pointer, owned by Pidls on success.
        unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &raw mut pidl, 0, None) }.map_err(
            |source| PlatformError::Path {
                path: path.clone(),
                source: source.into(),
            },
        )?;
        pidls.0.push(pidl);
    }
    Ok(pidls)
}

fn build(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    defer: &[String],
    window: HWND,
) -> Result<(ShellMenu, ReadTiming), PlatformError> {
    if paths.is_empty() {
        return Ok((ShellMenu::default(), ReadTiming::default()));
    }
    let started = Instant::now();
    let pidls = parse_pidls(paths)?;
    // Owner is this thread's hidden window, so messages extensions send while building the
    // menu (e.g. "Send to" finishing its list) are handled here. Arke's window becomes the
    // owner only when invoking, as the dialog parent.
    let owner = window;
    let menu: IContextMenu = if background {
        // Folder background: the folder's own view object menu (New, Open in Terminal,
        // third-party background items).
        // SAFETY: plain COM call on this STA thread.
        let desktop: IShellFolder = unsafe { SHGetDesktopFolder() }?;
        // SAFETY: binds from the desktop down to the folder; pidls.0[0] is a valid absolute PIDL.
        let folder: IShellFolder = unsafe { desktop.BindToObject(pidls.0[0], None) }?;
        // SAFETY: owner is this thread's window.
        let menu: IContextMenu = unsafe { folder.CreateViewObject(owner) }?;
        set_background_site(&menu, &paths[0]);
        menu
    } else {
        items_object(paths, &pidls.0, owner)?
    };
    let (menu, mut timing) = fill_timed(
        menu,
        owner,
        pidls,
        menu_directory(paths, background),
        query_flags(extended),
        defer,
    )?;
    timing.read_ms = millis(started.elapsed());
    Ok((menu, timing))
}

/// The items' own UI object (their `IContextMenu` or `IDataObject`). Items of one folder are
/// asked of that folder by their IDs in it, as File Explorer asks. Items from different folders
/// (search results, #413) have no one folder to ask: they are asked of the desktop by their full
/// IDs, where each absolute ID is an item of its own. That is the shape Arke's drags give such
/// items too (`fileops::drag_data_object`). The one menu then has the commands for all of
/// them, third-party ones included, as File Explorer's search results do. Opening several files
/// at once asks the same way (`open_together`, #1979). `pidls` are the absolute IDs of `paths`.
pub(crate) fn items_object<T: Interface>(
    paths: &[PathBuf],
    pidls: &[*mut ITEMIDLIST],
    owner: HWND,
) -> windows::core::Result<T> {
    let one_folder = paths
        .windows(2)
        .all(|pair| pair[0].parent() == pair[1].parent());
    if one_folder && let Some(&first) = pidls.first() {
        // SAFETY: first is a valid absolute PIDL.
        let folder: IShellFolder = unsafe { SHBindToParent(first, None) }?;
        let children: Vec<*const ITEMIDLIST> = pidls
            .iter()
            // SAFETY: ILFindLastID points into the same allocation, valid until pidls is freed.
            .map(|&p| unsafe { ILFindLastID(p) }.cast_const())
            .collect();
        // SAFETY: the PIDLs in children are valid for the call.
        return unsafe { folder.GetUIObjectOf(owner, &children, None) };
    }
    // SAFETY: plain COM call on this STA thread.
    let desktop: IShellFolder = unsafe { SHGetDesktopFolder() }?;
    let full: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p.cast_const()).collect();
    // SAFETY: the absolute PIDLs are valid for the call; the desktop takes them as its items.
    unsafe { desktop.GetUIObjectOf(owner, &full, None) }
}

/// The folder a menu for `paths` is for: the folder itself for its background, else the items'
/// folder. NUL-terminated, for [`Session::directory`].
fn menu_directory(paths: &[PathBuf], background: bool) -> Vec<u16> {
    let first = paths
        .first()
        .map_or_else(|| Path::new(""), PathBuf::as_path);
    let folder = if background {
        first
    } else {
        first.parent().unwrap_or(first)
    };
    wide(folder.as_os_str())
}

/// A menu whose entries are already known (one command read on its own, `one.rs`) as this
/// thread's current session: `menu` runs its item like any other menu's.
fn fill_single(
    menu: IContextMenu,
    owner: HWND,
    pidls: Pidls,
    directory: Vec<u16>,
    entries: Vec<ShellMenuEntry>,
) -> Result<ShellMenu, PlatformError> {
    // SAFETY: creates an empty popup menu; Session calls DestroyMenu.
    let hmenu = unsafe { CreatePopupMenu() }?;
    let session = Session {
        id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
        menu,
        hmenu,
        owner,
        pidls,
        directory,
        lazy: Vec::new(),
    };
    let result = ShellMenu {
        session: session.id,
        entries,
        partial: false,
        filling: Vec::new(),
    };
    CURRENT.with(|c| *c.borrow_mut() = Some(session));
    Ok(result)
}

/// The `uFlags` of `QueryContextMenu`: what File Explorer passes always includes `CMF_EXPLORE`.
/// A bare `CMF_NORMAL` (0) is what shell code passes for a double-click or a probe, and some
/// extensions return at once on it, adding nothing (#439). `extended`: Shift was held.
const fn query_flags(extended: bool) -> u32 {
    let flags = CMF_NORMAL | CMF_EXPLORE;
    if extended {
        flags | CMF_EXTENDEDVERBS
    } else {
        flags
    }
}

/// Reads `menu` into a [`Session`] that becomes this thread's current menu, asked for with
/// `flags` ([`query_flags`] for a context menu), leaving the submenus labelled as in `defer` to
/// fill right after ([`Reader::defer`]), and how long it took (all but [`ReadTiming::read_ms`],
/// which the caller knows).
fn fill_timed(
    menu: IContextMenu,
    owner: HWND,
    pidls: Pidls,
    directory: Vec<u16>,
    flags: u32,
    defer: &[String],
) -> Result<(ShellMenu, ReadTiming), PlatformError> {
    // SAFETY: creates an empty popup menu; Session calls DestroyMenu.
    let hmenu = unsafe { CreatePopupMenu() }?;
    let mut session = Session {
        id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
        menu,
        hmenu,
        owner,
        pidls,
        directory,
        lazy: Vec::new(),
    };
    let adding = Instant::now();
    // SAFETY: hmenu is valid; command IDs range over 1..=0x7FFF.
    let hr = unsafe { session.menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, flags) };
    let add_ms = millis(adding.elapsed());
    if hr.is_err() {
        return Err(windows::core::Error::from(hr).into());
    }
    stuck::phase(|| stuck::Phase::Reading);
    let mut reader = Reader::new(&session.menu, 0);
    reader.defer = defer;
    let entries = reader.read_menu(hmenu, 0);
    session.lazy = reader.lazy;
    let result = ShellMenu {
        session: session.id,
        entries,
        partial: reader.partial,
        filling: reader.filling,
    };
    let timing = ReadTiming {
        read_ms: 0,
        add_ms,
        submenus: reader.slow,
    };
    CURRENT.with(|c| *c.borrow_mut() = Some(session));
    Ok((result, timing))
}

/// One extension's menu: created and initialized the way File Explorer does it for its own
/// menu (the selected items as a data object, or the folder for its empty space, and the key it is
/// registered under), then read like a whole menu.
fn build_handler(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    handler: &MenuHandler,
    window: HWND,
) -> Result<ShellMenu, PlatformError> {
    if paths.is_empty() {
        return Ok(ShellMenu::default());
    }
    if handler.kind != HandlerKind::Extension {
        return one::build(paths, background, handler, window);
    }
    // Send To with its label known: no need to create Windows' extension at all (#278).
    if !background
        && handler.is_send_to()
        && let Some(label) = one::cached_send_to_label()
    {
        return one::send_to(paths, label, window);
    }
    let pidls = parse_pidls(paths)?;
    let owner = window;
    // Either one, never both: an extension given a folder takes it for the menu of the folder's
    // empty space, or of a drop on it. WinMerge compared it with the items (#1368).
    let (folder, data) = if background {
        (Some(pidls.0[0].cast_const()), None)
    } else {
        (None, Some(items_object(paths, &pidls.0, owner)?))
    };
    let mut steps = timing::Steps::default();
    let init = init_extension(handler, folder, data.as_ref(), &mut steps);
    if init.is_err() {
        timing::report(handler, "menu", &steps);
    }
    let menu: IContextMenu = init?.cast()?;
    // Send To: listed from its folder, not filled by the extension (`one.rs`, #278).
    if !background && handler.is_send_to() {
        let reading = Instant::now();
        let label = one::send_to_label(&menu).unwrap_or_else(|| handler.name.clone());
        steps.query = reading.elapsed();
        timing::report(handler, "menu", &steps);
        return one::send_to(paths, label, owner);
    }
    if background {
        set_background_site(&menu, &paths[0]);
    }
    let filled = fill_timed(
        menu,
        owner,
        pidls,
        menu_directory(paths, background),
        query_flags(extended),
        &[],
    );
    if let Ok((_, read)) = &filled {
        steps.query = Duration::from_millis(read.add_ms);
    }
    timing::report(handler, "menu", &steps);
    filled.map(|(menu, _)| menu)
}

/// One drag-and-drop handler's menu for `paths` let go on `folder`: created and initialized the
/// way File Explorer does it for the menu of a drop with the right button (the folder dropped on,
/// the dropped items as a data object, the key the handler is registered under), then read like
/// a whole menu. The data object is made here from the paths, so the handler gets the items
/// whether Arke dragged them or another program did, after that program's drag is over.
fn build_drop_handler(
    paths: &[PathBuf],
    folder: &Path,
    handler: &MenuHandler,
    window: HWND,
) -> Result<ShellMenu, PlatformError> {
    if paths.is_empty() {
        return Ok(ShellMenu::default());
    }
    // The items first, then the folder; the session keeps them all until the menu goes.
    let mut all = paths.to_vec();
    all.push(folder.to_path_buf());
    let pidls = parse_pidls(&all)?;
    let folder_pidl = pidls.0[paths.len()].cast_const();
    let data: IDataObject = items_object(paths, &pidls.0[..paths.len()], window)?;
    let mut steps = timing::Steps::default();
    let init = init_extension(handler, Some(folder_pidl), Some(&data), &mut steps);
    if init.is_err() {
        timing::report(handler, "drop menu", &steps);
    }
    let menu: IContextMenu = init?.cast()?;
    // A drop menu is asked for with no flags, as the shell's drop target asks for it.
    let filled = fill_timed(
        menu,
        window,
        pidls,
        wide(folder.as_os_str()),
        CMF_NORMAL,
        &[],
    );
    if let Ok((_, read)) = &filled {
        steps.query = Duration::from_millis(read.add_ms);
    }
    timing::report(handler, "drop menu", &steps);
    filled.map(|(menu, _)| menu)
}

/// Creates extension `handler` and initializes it as File Explorer does: with `data` (the selected
/// items), `folder` for its empty space, or both for a drop on it, and the key it is registered
/// under.
fn init_extension(
    handler: &MenuHandler,
    folder: Option<*const ITEMIDLIST>,
    data: Option<&IDataObject>,
    steps: &mut timing::Steps,
) -> Result<IShellExtInit, PlatformError> {
    let clsid_text = wide(&handler.clsid);
    // SAFETY: NUL-terminated.
    let clsid = unsafe { CLSIDFromString(PCWSTR(clsid_text.as_ptr())) }?;
    let creating = Instant::now();
    // SAFETY: plain COM creation on this STA thread.
    let created: windows::core::Result<IShellExtInit> =
        unsafe { CoCreateInstance(&raw const clsid, None, CLSCTX_INPROC_SERVER) };
    steps.create = creating.elapsed();
    let init = created?;
    let initializing = Instant::now();
    let key_name = wide(&handler.key);
    let mut key = HKEY::default();
    // SAFETY: key_name is NUL-terminated; the key is closed by the Owned below.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CLASSES_ROOT,
            PCWSTR(key_name.as_ptr()),
            None,
            KEY_READ,
            &raw mut key,
        )
    }
    .is_ok();
    // SAFETY: RegOpenKeyExW just opened this key for us; Owned closes it once.
    let key = opened.then(|| unsafe { Owned::new(key) });
    // SAFETY: folder and data are valid for the call (the caller holds them); the key only
    // while it is open.
    let initialized = unsafe { init.Initialize(folder, data, key.as_deref().copied()) };
    steps.initialize = initializing.elapsed();
    // Closed right away; extensions that keep the key duplicate it.
    drop(key);
    initialized?;
    Ok(init)
}

/// File Explorer's view is the site of its empty-space menu, and some extensions ask it what the
/// menu is for: Windows' Sharing fills "Give access to" from it and leaves it empty without one.
/// Gives the menu a stand-in view of `folder` (`windows/viewsite.rs`).
fn set_background_site(menu: &IContextMenu, folder: &Path) {
    let Some(site) = viewsite::background_site(folder) else {
        return;
    };
    if let Ok(with_site) = menu.cast::<IObjectWithSite>() {
        // SAFETY: plain COM call on this STA thread; the menu keeps its own reference.
        let set = unsafe { with_site.SetSite(&site) };
        // Logged: the menu works without its site, but Sharing's "Give access to" stays empty.
        if let Err(err) = set {
            log::debug!(
                "no site for the empty-space menu of {}: {err}",
                folder.display()
            );
        }
    }
}

/// Submenu `index` of the current menu `session`, filled now: the extension gets
/// `WM_INITMENUPOPUP` as when File Explorer opens it, then it is read like the rest of the menu.
/// Submenus inside it that are still empty become lazy in turn.
fn fill_lazy(session: u64, index: u32) -> Result<Vec<ShellMenuEntry>, PlatformError> {
    let found = CURRENT.with(|c| {
        let c = c.borrow();
        let s = c.as_ref().filter(|s| s.id == session)?;
        let lazy = *s.lazy.get(index as usize)?;
        Some((s.menu.clone(), lazy, s.lazy.len()))
    });
    let (menu, lazy, known) = found.ok_or(PlatformError::MenuExpired)?;
    // SAFETY: plain check; the menu belongs to the session, which is still current.
    if !unsafe { IsMenu(lazy.hmenu) }.as_bool() {
        return Err(PlatformError::MenuExpired);
    }
    // The current menu is not borrowed meanwhile: messages the extension sends while filling
    // reach it through the window procedure.
    init_submenu(&menu, lazy.hmenu, lazy.pos, true);
    let mut reader = Reader::new(&menu, known);
    let entries = reader.read_menu(lazy.hmenu, lazy.depth);
    CURRENT.with(|c| {
        if let Some(s) = c.borrow_mut().as_mut().filter(|s| s.id == session) {
            s.lazy.extend(reader.lazy);
        }
    });
    Ok(entries)
}

/// Reads a menu into entries, keeping submenus that are still empty for later ([`Lazy`]).
struct Reader<'a> {
    menu: &'a IContextMenu,
    budget: usize,
    /// Empty submenus found, numbered from `first_lazy`.
    lazy: Vec<Lazy>,
    first_lazy: usize,
    /// Something wasn't read in full ([`ShellMenu::partial`]).
    partial: bool,
    /// Submenus left still filling ([`ShellMenu::filling`]).
    filling: Vec<(u32, String)>,
    /// Labels of submenus not asked to fill now: they took a while before, so they are left
    /// to fill right after the menu is in, like one still filling, and the menu doesn't wait on
    /// them (#726). File Explorer fills a submenu only when it opens.
    defer: &'a [String],
    /// Submenus that took [`SLOW_SUBMENU`] or more to fill when asked ([`ReadTiming::submenus`]).
    slow: Vec<(String, u64)>,
}

impl<'a> Reader<'a> {
    const fn new(menu: &'a IContextMenu, first_lazy: usize) -> Self {
        Self {
            menu,
            budget: MAX_ITEMS,
            lazy: Vec::new(),
            first_lazy,
            partial: false,
            filling: Vec::new(),
            defer: &[],
            slow: Vec::new(),
        }
    }

    /// Reads one menu level. Submenus get `WM_INITMENUPOPUP` first, since "Send to",
    /// "Open with" and others fill their content only then.
    fn read_menu(&mut self, hmenu: HMENU, depth: usize) -> Vec<ShellMenuEntry> {
        // SAFETY: hmenu is a valid menu.
        let count = unsafe { GetMenuItemCount(Some(hmenu)) };
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for pos in 0..u32::try_from(count).unwrap_or(0) {
            if self.budget == 0 {
                self.partial = true;
                break;
            }
            let Some(entry) = self.read_item(hmenu, pos, depth) else {
                continue;
            };
            // Extensions that refill a submenu can add the same command twice; keep one.
            if let ShellMenuEntry::Item { id, .. } = &entry
                && !seen.insert(*id)
            {
                continue;
            }
            self.budget -= 1;
            out.push(entry);
        }
        tidy_separators(out)
    }

    fn read_item(&mut self, hmenu: HMENU, pos: u32, depth: usize) -> Option<ShellMenuEntry> {
        let menu = self.menu;
        let mut info = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE
                | MIIM_STATE
                | MIIM_ID
                | MIIM_SUBMENU
                | MIIM_STRING
                | MIIM_BITMAP
                | MIIM_CHECKMARKS,
            ..Default::default()
        };
        // First call only asks for the string length.
        // SAFETY: info.cbSize is set; with a null dwTypeData only cch is returned.
        unsafe { GetMenuItemInfoW(hmenu, pos, true, &raw mut info) }.ok()?;
        if info.fType.0 & MFT_SEPARATOR.0 != 0 {
            return Some(ShellMenuEntry::Separator);
        }
        if info.fType.0 & MFT_BITMAP.0 != 0 {
            return None;
        }
        let mut text = vec![0u16; info.cch as usize + 1];
        info.dwTypeData = PWSTR(text.as_mut_ptr());
        info.cch += 1;
        // SAFETY: text has room for cch u16s including the NUL.
        unsafe { GetMenuItemInfoW(hmenu, pos, true, &raw mut info) }.ok()?;
        let len = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        log_unusual_text(&text[..len], info.fType.0, info.fState.0);
        let (label, access) = read_label(&String::from_utf16_lossy(&text[..len]));
        // Owner-draw items without text can't be read; skip them.
        if label.is_empty() {
            return None;
        }
        let enabled = info.fState.0 & MFS_DISABLED.0 == 0;
        let icon = item_icon(info.hbmpItem).or_else(|| item_icon(info.hbmpUnchecked));
        if !info.hSubMenu.is_invalid() {
            if depth + 1 >= MAX_DEPTH {
                return None;
            }
            // "Send to" is listed by Arke itself, beside this menu (`one.rs`): not waited for
            // here, where it took 0.7 to 1.6 s to fill and was often cut short. Kept to fill
            // when it opens, should that list not be there (#278).
            let send_to = one::cached_send_to_label().is_some_and(|l| l == label);
            // Nor is any other submenu still filling: the menu comes now, and it is filled
            // right after (`filling`), so no extension holds the whole menu up (#278). One that
            // took a while to fill before isn't even asked now: it is filled right after too
            // (#726).
            let deferred = !send_to && self.defer.contains(&label);
            let asked = Instant::now();
            let settled = send_to
                || !deferred && {
                    stuck::phase(|| stuck::Phase::Submenu(label.clone()));
                    let settled = init_submenu(menu, info.hSubMenu, pos, false);
                    stuck::phase(|| stuck::Phase::Reading);
                    settled
                };
            let took = asked.elapsed();
            if !send_to && !deferred && took >= SLOW_SUBMENU {
                self.slow.push((label.clone(), millis(took)));
            }
            self.partial |= !settled;
            let children = if send_to || !settled {
                Vec::new()
            } else {
                self.read_menu(info.hSubMenu, depth + 1)
            };
            // Items there that can't be read (owner-drawn, bitmaps, submenus past the depth
            // limit) leave nothing to show, now or later: dropped. Only a submenu with no items
            // at all is one its extension fills on opening.
            if children.is_empty()
                && settled
                && !send_to
                && !keeps_for_opening(item_count(info.hSubMenu))
            {
                return None;
            }
            // Left to fill when it opens: not read yet (Send To aside, read on its own).
            self.partial |= children.is_empty() && !send_to;
            let lazy = children.is_empty().then(|| {
                self.lazy.push(Lazy {
                    hmenu: info.hSubMenu,
                    pos,
                    depth: depth + 1,
                });
                u32::try_from(self.first_lazy + self.lazy.len() - 1).unwrap_or(u32::MAX)
            });
            if let Some(index) = lazy.filter(|_| !settled && !send_to) {
                self.filling.push((index, label.clone()));
            }
            return Some(ShellMenuEntry::Submenu {
                label,
                access,
                enabled,
                icon,
                children,
                lazy,
            });
        }
        Some(ShellMenuEntry::Item {
            id: info.wID,
            verb: item_verb(menu, info.wID),
            label,
            access,
            enabled,
            checked: info.fState.0 & MFS_CHECKED.0 != 0,
            default: info.fState.0 & MFS_DEFAULT.0 != 0,
            icon,
        })
    }
}

/// Texts [`log_unusual_text`] has logged already.
static UNUSUAL_TEXTS: parking_lot::Mutex<Option<std::collections::HashSet<Vec<u16>>>> =
    parking_lot::Mutex::new(None);

/// Logs, once per distinct text, the raw code units and type flags of a row whose text looks
/// garbled (#2293): an owner-drawn row (`MFT_OWNERDRAW`), whose text may be no text at all, or
/// pairs of ASCII codes, which is what ANSI bytes taken for UTF-16 look like. Any other text,
/// Chinese or not, is ordinary. Nothing is done with the text beyond this.
fn log_unusual_text(units: &[u16], ftype: u32, state: u32) {
    let printable = |byte: u16| (0x20..0x7f).contains(&byte);
    let paired = !units.is_empty()
        && units
            .iter()
            .all(|&unit| printable(unit >> 8) && printable(unit & 0xff));
    let drawn = ftype & MFT_OWNERDRAW.0 != 0 && units.iter().any(|&unit| unit >= 0x80);
    if !paired && !drawn {
        return;
    }
    let first = UNUSUAL_TEXTS
        .lock()
        .get_or_insert_with(Default::default)
        .insert(units.to_vec());
    if first {
        let shown = &units[..units.len().min(64)];
        log::info!(
            "menu row text: type {ftype:#x}, state {state:#x}, {} units {shown:04x?}",
            units.len()
        );
    }
}

/// Canonical verb ("open", "copy", "delete", ...) used to spot items that duplicate Arke's
/// own menu. Many extension items have none.
pub(crate) fn item_verb(menu: &IContextMenu, id: u32) -> Option<String> {
    let offset = (id as usize).checked_sub(1)?;
    let mut buf = [0u16; 64];
    // SAFETY: with GCS_VERBW pszname is a buffer of cchmax u16s; offset is the command ID
    // minus the idCmdFirst passed to QueryContextMenu.
    unsafe {
        menu.GetCommandString(
            offset,
            GCS_VERBW,
            None,
            PSTR(buf.as_mut_ptr().cast()),
            buf.len() as u32,
        )
    }
    .ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let verb = String::from_utf16_lossy(&buf[..len]);
    (!verb.is_empty()).then_some(verb)
}

/// Lets the extension fill a submenu (`WM_INITMENUPOPUP`: wParam is the submenu, low word
/// of lParam its position in the parent). "Send to" fills in the background and shows a
/// blank placeholder until ready, so pump messages and ask again. The first fill takes
/// about 0.7 s, later ones are near instant; the wait is capped at about 1.5 s.
///
/// While the whole menu is read (`opening` false), nothing is waited for: a submenu its extension
/// left with no items at all (not even a placeholder) is kept and asked again when the user opens
/// it ([`fill_lazy`], `opening` true); Windows' Sharing did that to "Give access to" on a
/// folder's empty space, which held that menu up for the whole 1.5 s. One still filling (a
/// placeholder, no text yet) is left too, and filled right after the menu is in (#278): any
/// extension doing that held the whole menu up the same way.
///
/// Returns whether the submenu settled: false when it is still filling (not waited for, the
/// wait ran out, or it gave way to a command).
fn init_submenu(menu: &IContextMenu, submenu: HMENU, pos: u32, opening: bool) -> bool {
    let lparam = LPARAM(isize::try_from(pos).unwrap_or_default());
    let init = || {
        let _ = forward_menu_msg(menu, WM_INITMENUPOPUP, WPARAM(submenu.0 as usize), lparam);
    };
    init();
    if has_text(submenu) {
        return true;
    }
    if !opening {
        return item_count(submenu) <= 0;
    }
    // Slow submenus like "Send to" fill gradually; done once the item count is stable for a
    // few rounds. Only these get the message again (they refill fully each time).
    let mut last = -1;
    let mut stable = 0;
    for round in 0..INIT_TRIES {
        // A command picked (or the menu closed) meanwhile goes first; this fill ends with what
        // is there.
        if opening && urgent_waiting() {
            return false;
        }
        pump_messages();
        std::thread::sleep(Duration::from_millis(30));
        init();
        if !has_text(submenu) {
            // Opened and still without a single item: not much longer.
            if opening && round + 1 >= EMPTY_TRIES && item_count(submenu) <= 0 {
                return false;
            }
            continue;
        }
        let count = item_count(submenu);
        if count == last {
            stable += 1;
            if stable >= 3 {
                return true;
            }
        } else {
            last = count;
            stable = 0;
        }
    }
    false
}

/// Items in `hmenu`, of any kind (-1 if it isn't a menu).
fn item_count(hmenu: HMENU) -> i32 {
    // SAFETY: plain query; an invalid handle answers -1.
    unsafe { GetMenuItemCount(Some(hmenu)) }
}

/// Whether a submenu holding `count` items, none of them readable, is one its extension fills
/// only when it opens: it has no items at all (`GetMenuItemCount` 0). One with items Arke can't
/// read (owner-drawn, bitmaps, deeper than it goes) stays that way.
const fn keeps_for_opening(count: i32) -> bool {
    count == 0
}

/// Whether the menu has any item with text, or a submenu.
fn has_text(hmenu: HMENU) -> bool {
    // SAFETY: hmenu is a valid menu.
    let count = unsafe { GetMenuItemCount(Some(hmenu)) };
    (0..u32::try_from(count).unwrap_or(0)).any(|pos| {
        let mut info = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STRING | MIIM_SUBMENU,
            ..Default::default()
        };
        // SAFETY: only queries the string length (dwTypeData is null).
        unsafe { GetMenuItemInfoW(hmenu, pos, true, &raw mut info) }.is_ok()
            && info.fType.0 & MFT_SEPARATOR.0 == 0
            && (info.cch > 0 || !info.hSubMenu.is_invalid())
    })
}

/// Item bitmap. `HBMMENU_*` values (1..=11, -1) are system icon IDs, not real bitmaps.
fn item_icon(bitmap: HBITMAP) -> Option<arke_core::thumbs::Thumbnail> {
    let raw = bitmap.0 as isize;
    if (-1..=11).contains(&raw) {
        return None;
    }
    crate::windows::icons::bitmap_pixels(bitmap)
}

/// The label and its access key from Windows' menu text: `&Open` is "Open" with key O,
/// `開啟(&O)` is "開啟" with key O written after it, `&&` is a literal `&`, and the shortcut text
/// after a tab goes. A marker on something that isn't a letter or digit gives no key.
pub(crate) fn parse_label(raw: &str) -> (String, Option<Access>) {
    let text = raw.split('\t').next().unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    let mut key: Option<(char, usize)> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('&') => {
                out.push('&');
                chars.next();
            }
            // Only the first marker counts, as in Windows.
            Some(next) if key.is_none() && next.is_alphanumeric() => key = Some((next, out.len())),
            _ => {}
        }
    }
    let start = out.len() - out.trim_start().len();
    let body = out.trim();
    // CJK menus write the key after the text, as "Open(&O)": the key is the one in parentheses.
    if let Some((head, _)) = key_suffix(body)
        && let Some((c, at)) = key
        && at == start + head.len() + 1
    {
        let access = Access { key: c, at: None };
        return (head.trim_end().to_owned(), Some(access));
    }
    let access = key.and_then(|(key, at)| {
        let at = at.checked_sub(start).filter(|at| *at < body.len())?;
        Some(Access { key, at: Some(at) })
    });
    (body.to_owned(), access)
}

/// `Head(K)` with a single letter or digit between the parentheses.
fn key_suffix(text: &str) -> Option<(&str, char)> {
    let (head, key) = text.strip_suffix(')')?.rsplit_once('(')?;
    let mut chars = key.chars();
    let c = chars.next()?;
    (chars.next().is_none() && c.is_ascii_alphanumeric()).then_some((head, c))
}

/// [`parse_label`] for a label read from Windows, where a CJK menu may also write the key after
/// the text without marking it (`Open(O)`): that is dropped too, as the label is the text only.
pub(crate) fn read_label(raw: &str) -> (String, Option<Access>) {
    let (label, access) = parse_label(raw);
    if access.is_some_and(|a| a.at.is_none()) {
        return (label, access);
    }
    match key_suffix(&label) {
        Some((head, _)) => {
            let head = head.trim_end().to_owned();
            let access = access.filter(|a| a.at.is_some_and(|at| at < head.len()));
            (head, access)
        }
        None => (label, access),
    }
}

/// Menu text without access-key markers (`&O`, `(&O)`) or the shortcut text after a tab.
pub(crate) fn clean_label(raw: &str) -> String {
    read_label(raw).0
}

/// Whether Windows is set to always underline access keys (Settings > Accessibility > Keyboard,
/// `SPI_GETKEYBOARDCUES`). Reads one system parameter: asked once as a menu opens.
pub fn keyboard_cues_always() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETKEYBOARDCUES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    // Tests (the app's too) draw menus the same on every machine.
    if cfg!(any(test, feature = "test-support")) {
        return false;
    }
    let mut on = windows::core::BOOL::from(false);
    // SAFETY: on is a correctly sized out param.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETKEYBOARDCUES,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_ok() && on.as_bool()
}

fn invoke_in(
    session: &Session,
    id: u32,
    client_point: (i32, i32),
    owner: Option<WindowRef>,
) -> Result<(), PlatformError> {
    let owner = owner.map_or(session.owner, |h| HWND(h.raw() as *mut _));
    let mut pt = POINT {
        x: client_point.0,
        y: client_point.1,
    };
    // Ignored: the point only says where a command may put its window, and it fails only for a
    // window that is gone.
    // SAFETY: owner is the Arke window or this thread's hidden window; pt is a valid in/out pointer.
    let _ = unsafe { ClientToScreen(owner, &raw mut pt) };
    let Some(verb) = (id as usize).checked_sub(1) else {
        return Ok(());
    };
    if item_verb(&session.menu, id).is_some_and(|verb| viewsite::acts_on_selection(&verb))
        && let Ok(items) = session.pidls.items()
    {
        viewsite::show_selection(&session.menu, items, owner);
    }
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: owner,
        // MAKEINTRESOURCE: the low word is the command offset (IDs start at 1 in QueryContextMenu).
        lpVerb: PCSTR(verb as *const u8),
        lpVerbW: PCWSTR(verb as *const u16),
        lpDirectoryW: PCWSTR(session.directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: pt,
        ..Default::default()
    };
    // SAFETY: info is a fully initialized CMINVOKECOMMANDINFOEX with correct cbSize, which may
    // be passed as CMINVOKECOMMANDINFO.
    let ran = unsafe {
        session
            .menu
            .InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>())
    };
    match ran {
        // The command asked first ("Delete permanently", an administrator's prompt) and was told no.
        Err(e) if is_cancel(e.code()) => Ok(()),
        ran => ran.map_err(PlatformError::from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Extensions that return on a bare `CMF_NORMAL` (FastCopy's does) must still be asked for
    /// their items: the flags always carry what File Explorer's do (#439).
    #[test]
    fn query_flags_are_never_bare_normal() {
        assert_ne!(query_flags(false), CMF_NORMAL);
        assert_ne!(query_flags(true), CMF_NORMAL);
        assert_ne!(query_flags(false) & CMF_EXPLORE, 0);
        assert_eq!(query_flags(false) & CMF_EXTENDEDVERBS, 0);
        assert_ne!(query_flags(true) & CMF_EXTENDEDVERBS, 0);
    }

    /// #278: once the menu host knows "Send to" (it lists it itself), reading the whole Windows
    /// menu doesn't wait for Windows' own to fill: it is left to fill when opened. Prints how
    /// long the whole menu took both ways.
    #[test]
    #[ignore = "reads this machine's Windows menu; run by hand"]
    #[expect(
        clippy::print_stderr,
        reason = "a by-hand measurement prints what it found"
    )]
    fn the_whole_menu_doesnt_wait_for_send_to() {
        let tmp_dir = crate::windows::long_tempdir("arke-whole-sendto-");
        let file = tmp_dir.path().join("sendto.txt");
        std::fs::write(&file, "x").unwrap();
        let read = || {
            let started = std::time::Instant::now();
            let menu = query(std::slice::from_ref(&file), false, false).unwrap();
            let took = started.elapsed();
            release(menu.session);
            (menu, took)
        };
        let (_, cold) = read();
        let (before, waited) = read();
        warm_send_to(&file);
        let label = one::cached_send_to_label().expect("Send To's label");
        let (after, took) = read();
        let send_to = |menu: &ShellMenu| {
            menu.entries.iter().find_map(|e| match e {
                ShellMenuEntry::Submenu {
                    label: l,
                    children,
                    lazy,
                    ..
                } if *l == label => Some((children.len(), lazy.is_some())),
                _ => None,
            })
        };
        eprintln!(
            "cold {cold:?}; waiting for Send To {waited:?} {:?}; not waiting {took:?} {:?}",
            send_to(&before),
            send_to(&after)
        );
        let names: Vec<String> = before
            .entries
            .iter()
            .find_map(|e| match e {
                ShellMenuEntry::Submenu {
                    label: l, children, ..
                } if *l == label => Some(
                    children
                        .iter()
                        .map(|c| match c {
                            ShellMenuEntry::Item { label, verb, .. } => {
                                format!("{label} [{verb:?}]")
                            }
                            ShellMenuEntry::Submenu { label, .. } => format!("{label} ›"),
                            ShellMenuEntry::Separator => "---".into(),
                        })
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        eprintln!("Windows' own: {names:?}");
        assert_eq!(send_to(&after), Some((0, true)));
    }

    /// Prints this machine's Windows menu for a folder's empty space, a folder and a file, with
    /// each row's verb, a submenu's own included. Runs nothing. By hand:
    /// `cargo nextest run --workspace --run-ignored only --no-capture prints_the_menu_with_verbs`.
    #[test]
    #[ignore = "loads this machine's shell extensions; run by hand"]
    #[expect(clippy::print_stdout, reason = "a report printed for a run by hand")]
    fn prints_the_menu_with_verbs() {
        fn print(entries: &[ShellMenuEntry], depth: usize) {
            for e in entries {
                let pad = "  ".repeat(depth);
                match e {
                    ShellMenuEntry::Item { label, verb, .. } => println!("{pad}{label} {verb:?}"),
                    ShellMenuEntry::Submenu {
                        label,
                        children,
                        lazy,
                        ..
                    } => {
                        println!("{pad}{label} › lazy {lazy:?}");
                        print(children, depth + 1);
                    }
                    ShellMenuEntry::Separator => println!("{pad}---"),
                }
            }
        }
        let tmp_dir = crate::windows::long_tempdir("arke-verbs-");
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("verbs.txt");
        std::fs::write(&file, "x").unwrap();
        for (name, path, background) in [
            ("empty space", &dir, true),
            ("folder", &dir, false),
            ("file", &file, false),
        ] {
            println!("== {name}");
            let menu = query(std::slice::from_ref(path), background, false).unwrap();
            print(&menu.entries, 0);
            release(menu.session);
        }
    }

    /// A folder background's command registered only for backgrounds (`Directory\Background\shell`,
    /// like Everything's "Search Everything...") runs (#184). Needs such a command:
    /// `ARKE_BG_VERB=<part of its label> cargo nextest run -p arke-app --run-ignored only background_only`.
    #[test]
    #[ignore = "needs a background-only shell command installed"]
    fn background_only_commands_run() {
        fn find(entries: &[ShellMenuEntry], part: &str) -> Option<(u32, String)> {
            entries.iter().find_map(|e| match e {
                ShellMenuEntry::Item { id, label, .. } if label.contains(part) => {
                    Some((*id, label.clone()))
                }
                ShellMenuEntry::Submenu { children, .. } => find(children, part),
                _ => None,
            })
        }
        let part = std::env::var("ARKE_BG_VERB").unwrap_or_else(|_| "Everything".into());
        let tmp_dir = tempfile::tempdir().unwrap();
        let folder = tmp_dir.path().to_path_buf();
        let menu = query(std::slice::from_ref(&folder), true, false).unwrap();
        let (id, label) = find(&menu.entries, &part).expect("the command is in the menu");
        let result = invoke(menu.session, id, (0, 0), None);
        assert!(result.is_ok(), "{label}: {result:?}");
    }

    /// On this machine: Windows' Sharing submenu ("Give access to") lists its items on a folder
    /// and on the folder's empty space, as in File Explorer (on empty space it used to be dropped,
    /// after holding the menu up for 1.5 s). Submenus still empty when read are filled as if
    /// opened. Prints both menus; runs nothing. By hand:
    /// `cargo nextest run -p arke-app --run-ignored only --no-capture give_access_to_lists_its_items`.
    #[test]
    #[ignore = "loads this machine's shell extensions; run by hand"]
    #[expect(clippy::print_stdout, reason = "a report printed for a run by hand")]
    fn give_access_to_lists_its_items() {
        /// The entries as text, submenus with their items (filled now when filled on opening).
        fn tree(session: u64, entries: &[ShellMenuEntry]) -> Vec<String> {
            entries
                .iter()
                .map(|e| match e {
                    ShellMenuEntry::Item { label, .. } => label.clone(),
                    ShellMenuEntry::Submenu {
                        label,
                        children,
                        lazy,
                        ..
                    } => {
                        let (children, how) = match lazy {
                            Some(index) => (
                                fill_submenu(session, *index).unwrap_or_default(),
                                " (filled on opening)",
                            ),
                            None => (children.clone(), ""),
                        };
                        format!("{label} ›{how} {:?}", tree(session, &children))
                    }
                    ShellMenuEntry::Separator => "-".into(),
                })
                .collect()
        }
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        // The submenu's name, from the Sharing extension's own menu for the folder.
        let sharing = crate::windows::menu_parts::handlers(std::slice::from_ref(&dir), false)
            .into_iter()
            .find(|h| {
                h.clsid
                    .eq_ignore_ascii_case("{f81e9010-6ea4-11ce-a7ff-00aa003ca9f6}")
            });
        let Some(sharing) = sharing else {
            println!("Sharing isn't registered here");
            return;
        };
        let own = query_handler(std::slice::from_ref(&dir), false, false, &sharing, 1).unwrap();
        let name = own
            .entries
            .iter()
            .find_map(|e| match e {
                ShellMenuEntry::Submenu { label, .. } => Some(label.clone()),
                _ => None,
            })
            .expect("Sharing's submenu");
        release(own.session);
        for (what, background) in [("folder", false), ("background", true)] {
            let started = std::time::Instant::now();
            let menu = query(std::slice::from_ref(&dir), background, false).unwrap();
            let read = started.elapsed().as_millis();
            let lines = tree(menu.session, &menu.entries);
            println!("{what}: read in {read} ms");
            for line in &lines {
                println!("  {line}");
            }
            let give = lines
                .iter()
                .find(|l| l.starts_with(&format!("{name} ›")))
                .unwrap_or_else(|| panic!("{what}: no {name}"));
            assert!(!give.ends_with("[]"), "{what}: {give}");
            release(menu.session);
        }
    }

    /// #413: items from two folders (search results) get one Windows menu with the commands for
    /// both, as File Explorer's search results do.
    #[test]
    #[ignore = "reads this machine's Windows menu; run by hand"]
    fn items_from_two_folders_get_one_menu() {
        let tmp_dir = crate::windows::long_tempdir("arke-two-folders-");
        let base = tmp_dir.path().to_path_buf();
        let files: Vec<PathBuf> = ["a", "b"]
            .iter()
            .map(|dir| {
                let dir = base.join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                // The same name in both, as search results often have.
                let file = dir.join("arke-item.txt");
                std::fs::write(&file, "x").unwrap();
                file
            })
            .collect();
        let menu = query(&files, false, false);
        let menu = menu.expect("a menu for both items");
        let verbs: Vec<String> = menu
            .entries
            .iter()
            .filter_map(|e| match e {
                ShellMenuEntry::Item { verb, .. } => verb.clone(),
                _ => None,
            })
            .collect();
        release(menu.session);
        assert!(
            verbs.iter().any(|v| v.eq_ignore_ascii_case("properties")),
            "{verbs:?}"
        );
    }

    #[test]
    fn cleans_menu_labels() {
        assert_eq!(clean_label("&Open"), "Open");
        // zh-TW labels put the access key in parentheses after the text.
        assert_eq!(clean_label("開啟(&O)"), "開啟");
        assert_eq!(clean_label("傳送到(&N)"), "傳送到");
        // zh-CN uses the same style.
        assert_eq!(clean_label("打开(&O)"), "打开");
        assert_eq!(clean_label("发送到(&N)"), "发送到");
        assert_eq!(clean_label("Tom && Jerry"), "Tom & Jerry");
        assert_eq!(clean_label("Copy\tCtrl+C"), "Copy");
        assert_eq!(clean_label("7-Zip"), "7-Zip");
        assert_eq!(clean_label("Version (2)"), "Version");
        assert_eq!(clean_label("Size (MB)"), "Size (MB)");
    }

    /// The label and `(key, offset)`, the offset being `None` for the CJK form.
    fn parsed(raw: &str) -> (String, Option<(char, Option<usize>)>) {
        let (label, access) = parse_label(raw);
        (label, access.map(|a| (a.key, a.at)))
    }

    #[test]
    fn keeps_the_access_key_apart_from_the_label() {
        assert_eq!(parsed("&Open"), ("Open".into(), Some(('O', Some(0)))));
        assert_eq!(parsed("Cop&y"), ("Copy".into(), Some(('y', Some(3)))));
        assert_eq!(parsed("Save &1"), ("Save 1".into(), Some(('1', Some(5)))));
        // The CJK form keeps the key in parentheses after the text, as Windows draws it.
        assert_eq!(parsed("開啟(&O)"), ("開啟".into(), Some(('O', None))));
        assert_eq!(parsed("发送到(&N)"), ("发送到".into(), Some(('N', None))));
        // A key in the middle of a label that also ends in a parenthesized letter.
        assert_eq!(
            parsed("&Tools (x)"),
            ("Tools (x)".into(), Some(('T', Some(0))))
        );
    }

    #[test]
    fn a_literal_ampersand_or_no_marker_gives_no_key() {
        assert_eq!(parsed("Tom && Jerry"), ("Tom & Jerry".into(), None));
        assert_eq!(parsed("Open"), ("Open".into(), None));
        // A marker on something that isn't a letter or digit.
        assert_eq!(parsed("100&%"), ("100%".into(), None));
        assert_eq!(parsed("Ends with &"), ("Ends with".into(), None));
        // `&&` first, then the real marker.
        assert_eq!(parsed("A && &B"), ("A & B".into(), Some(('B', Some(4)))));
    }

    #[test]
    fn the_shortcut_after_a_tab_and_stray_spaces_leave_the_key_in_place() {
        assert_eq!(
            parsed("Cop&y\tCtrl+C"),
            ("Copy".into(), Some(('y', Some(3))))
        );
        assert_eq!(parsed("  &Open  "), ("Open".into(), Some(('O', Some(0)))));
        // Only the first marker counts.
        assert_eq!(
            parsed("&Open &With"),
            ("Open With".into(), Some(('O', Some(0))))
        );
        // Read from Windows, an unmarked trailing "(N)" is still dropped (as before), key or not.
        assert_eq!(read_label("開啟(O)"), ("開啟".into(), None));
        assert_eq!(read_label("Version (2)"), ("Version".into(), None));
        assert_eq!(
            read_label("&Open (2)"),
            ("Open".into(), parse_label("&Open").1)
        );
    }

    #[test]
    fn a_key_is_matched_without_regard_to_case() {
        let (_, access) = parse_label("Cu&t");
        let access = access.expect("a key");
        assert!(access.matches('t') && access.matches('T'));
        assert!(!access.matches('c'));
    }

    #[test]
    fn tidies_separators() {
        let item = |id| ShellMenuEntry::Item {
            id,
            verb: None,
            label: "x".into(),
            access: None,
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        };
        let out = tidy_separators(vec![
            ShellMenuEntry::Separator,
            item(1),
            ShellMenuEntry::Separator,
            ShellMenuEntry::Separator,
            item(2),
            ShellMenuEntry::Separator,
        ]);
        let shape: Vec<bool> = out
            .iter()
            .map(|e| matches!(e, ShellMenuEntry::Separator))
            .collect();
        assert_eq!(shape, [false, true, false]);
    }

    /// Reads the context menu of the built-in notepad.exe without invoking anything.
    #[test]
    fn reads_a_real_shell_menu() {
        let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
        let path = PathBuf::from(windir).join(r"System32\notepad.exe");
        let menu = query(&[path], false, false).expect("read the menu");
        assert!(!menu.entries.is_empty());
        let labels: Vec<&str> = menu
            .entries
            .iter()
            .filter_map(|e| match e {
                ShellMenuEntry::Item { label, .. } | ShellMenuEntry::Submenu { label, .. } => {
                    Some(label.as_str())
                }
                ShellMenuEntry::Separator => None,
            })
            .collect();
        assert!(
            labels.iter().all(|l| !l.contains('&')),
            "access key markers must be removed: {labels:?}"
        );
        release(menu.session);
    }

    #[expect(
        clippy::inline_always,
        clippy::ref_as_ptr,
        reason = "code generated by windows' implement macro"
    )]
    mod stub {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Shell::{
            CMINVOKECOMMANDINFO, IContextMenu, IContextMenu_Impl, IContextMenu2, IContextMenu2_Impl,
        };
        use windows::Win32::UI::WindowsAndMessaging::HMENU;
        use windows::core::{HRESULT, PSTR};

        /// A context menu that adds nothing, standing for an extension around hand-built menus.
        #[windows::core::implement(IContextMenu)]
        pub(super) struct Stub;

        impl IContextMenu_Impl for Stub_Impl {
            fn QueryContextMenu(&self, _: HMENU, _: u32, _: u32, _: u32, _: u32) -> HRESULT {
                HRESULT(0)
            }
            fn InvokeCommand(&self, _: *const CMINVOKECOMMANDINFO) -> windows::core::Result<()> {
                Ok(())
            }
            fn GetCommandString(
                &self,
                _: usize,
                _: u32,
                _: *const u32,
                _: PSTR,
                _: u32,
            ) -> windows::core::Result<()> {
                Err(windows::Win32::Foundation::E_NOTIMPL.into())
            }
        }

        /// A context menu whose submenus take a while to fill when asked, as "Open with" can
        /// (#726).
        #[windows::core::implement(IContextMenu2)]
        pub(super) struct SlowToFill;

        impl IContextMenu_Impl for SlowToFill_Impl {
            fn QueryContextMenu(&self, _: HMENU, _: u32, _: u32, _: u32, _: u32) -> HRESULT {
                HRESULT(0)
            }
            fn InvokeCommand(&self, _: *const CMINVOKECOMMANDINFO) -> windows::core::Result<()> {
                Ok(())
            }
            fn GetCommandString(
                &self,
                _: usize,
                _: u32,
                _: *const u32,
                _: PSTR,
                _: u32,
            ) -> windows::core::Result<()> {
                Err(windows::Win32::Foundation::E_NOTIMPL.into())
            }
        }

        impl IContextMenu2_Impl for SlowToFill_Impl {
            fn HandleMenuMsg(&self, _: u32, _: WPARAM, _: LPARAM) -> windows::core::Result<()> {
                std::thread::sleep(super::SLOW_TO_FILL);
                Ok(())
            }
        }
    }
    use stub::{SlowToFill, Stub};

    /// An extension that only notes what it is initialized with, made by this process.
    #[expect(
        clippy::inline_always,
        clippy::ref_as_ptr,
        reason = "code generated by windows' implement macro"
    )]
    mod noting {
        use std::cell::RefCell;
        use std::path::PathBuf;

        use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl, IDataObject};
        use windows::Win32::System::Registry::HKEY;
        use windows::Win32::UI::Shell::Common::ITEMIDLIST;
        use windows::Win32::UI::Shell::{
            CMINVOKECOMMANDINFO, IContextMenu, IContextMenu_Impl, IShellExtInit,
            IShellExtInit_Impl, SHGetPathFromIDListEx,
        };
        use windows::Win32::UI::WindowsAndMessaging::HMENU;
        use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PSTR, Ref};

        thread_local! {
            /// The folder it was given, and whether it was given items.
            pub(super) static GIVEN: RefCell<Vec<(Option<PathBuf>, bool)>> = const { RefCell::new(Vec::new()) };
        }

        #[windows::core::implement(IShellExtInit, IContextMenu)]
        struct Noting;

        impl IShellExtInit_Impl for Noting_Impl {
            fn Initialize(
                &self,
                folder: *const ITEMIDLIST,
                items: Ref<IDataObject>,
                _: HKEY,
            ) -> windows::core::Result<()> {
                let folder = (!folder.is_null()).then(|| {
                    let mut path = [0u16; 1024];
                    // SAFETY: a valid absolute ID list, and a buffer of that many units.
                    let _ = unsafe {
                        SHGetPathFromIDListEx(
                            folder,
                            &mut path,
                            windows::Win32::UI::Shell::GPFIDL_DEFAULT,
                        )
                    };
                    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                    PathBuf::from(String::from_utf16_lossy(&path[..end]))
                });
                GIVEN.with(|given| given.borrow_mut().push((folder, items.is_some())));
                Ok(())
            }
        }

        impl IContextMenu_Impl for Noting_Impl {
            fn QueryContextMenu(&self, _: HMENU, _: u32, _: u32, _: u32, _: u32) -> HRESULT {
                HRESULT(0)
            }
            fn InvokeCommand(&self, _: *const CMINVOKECOMMANDINFO) -> windows::core::Result<()> {
                Ok(())
            }
            fn GetCommandString(
                &self,
                _: usize,
                _: u32,
                _: *const u32,
                _: PSTR,
                _: u32,
            ) -> windows::core::Result<()> {
                Err(windows::Win32::Foundation::E_NOTIMPL.into())
            }
        }

        #[windows::core::implement(IClassFactory)]
        pub(super) struct Factory;

        impl IClassFactory_Impl for Factory_Impl {
            fn CreateInstance(
                &self,
                _: Ref<IUnknown>,
                iid: *const GUID,
                object: *mut *mut core::ffi::c_void,
            ) -> windows::core::Result<()> {
                let made: IUnknown = Noting.into();
                // SAFETY: COM's own pointers for this call.
                unsafe { made.query(iid, object) }.ok()
            }
            fn LockServer(&self, _: BOOL) -> windows::core::Result<()> {
                Ok(())
            }
        }
    }

    /// An extension's own menu is initialized as File Explorer does it: with the selected items and
    /// no folder, with the folder alone for its empty space, with both for a drop. Given the folder
    /// with the items, WinMerge compared three folders for two selected ones (#1368).
    #[test]
    fn an_extension_gets_the_folder_only_for_its_empty_space_or_a_drop() {
        use windows::Win32::System::Com::{
            CoRegisterClassObject, CoRevokeClassObject, IClassFactory, REGCLS_MULTIPLEUSE,
        };
        let class = windows::core::GUID::from_u128(0x5c2a7c11_7d5e_4b7b_9c55_0a1b2c3d4e5f);
        let handler = MenuHandler {
            key: "Directory".to_owned(),
            clsid: format!("{{{class:?}}}"),
            name: "noting".to_owned(),
            kind: HandlerKind::Extension,
            parent: None,
        };
        let tmp = crate::windows::long_tempdir("arke-ext-init-");
        let dir = tmp.path().to_path_buf();
        let items = [dir.join("one"), dir.join("two")];
        for item in &items {
            std::fs::create_dir(item).unwrap();
        }
        let given = std::thread::spawn(move || {
            // SAFETY: per-thread init, paired with OleUninitialize via OleGuard.
            unsafe { OleInitialize(None) }.unwrap();
            let _ole = OleGuard;
            let factory: IClassFactory = noting::Factory.into();
            // SAFETY: the factory lives until it is revoked below, on this thread.
            let registered = unsafe {
                CoRegisterClassObject(
                    &raw const class,
                    &factory,
                    CLSCTX_INPROC_SERVER,
                    REGCLS_MULTIPLEUSE,
                )
            }
            .unwrap();
            let none = HWND::default();
            build_handler(&items, false, false, &handler, none).unwrap();
            build_handler(std::slice::from_ref(&dir), true, false, &handler, none).unwrap();
            build_drop_handler(&items, &dir, &handler, none).unwrap();
            CURRENT.with(|c| c.borrow_mut().take());
            // SAFETY: what was registered above.
            unsafe { CoRevokeClassObject(registered) }.unwrap();
            (dir, noting::GIVEN.with(|given| given.borrow().clone()))
        })
        .join()
        .unwrap();
        let (dir, given) = given;
        assert_eq!(
            given,
            [(None, true), (Some(dir.clone()), false), (Some(dir), true)]
        );
    }

    /// How long [`SlowToFill`] takes to fill a submenu.
    const SLOW_TO_FILL: Duration = Duration::from_millis(150);

    /// A submenu that takes a while to fill when asked is named in the timing; once it is known
    /// (`defer`), the whole menu no longer asks it: it comes empty, to fill right after the menu
    /// is in, and the read doesn't wait on it (#726).
    #[test]
    fn a_submenu_slow_to_fill_is_named_then_left_for_after_the_menu() {
        use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, MF_STRING};
        let menu: IContextMenu2 = SlowToFill.into();
        let menu: IContextMenu = menu.cast().unwrap();
        // SAFETY: made here; Owned destroys it, its submenus too, once.
        let top = unsafe { Owned::new(popup()) };
        let sub = add_submenu(*top, w!("Open with"));
        // SAFETY: valid menu; the text is static.
        unsafe { AppendMenuW(sub, MF_STRING, 7, w!("Notepad")) }.unwrap();

        // Asked, and waited for: read with its item, and named as slow.
        let mut reader = Reader::new(&menu, 0);
        let entries = reader.read_menu(*top, 0);
        assert!(
            matches!(
                &entries[..],
                [ShellMenuEntry::Submenu { children, lazy: None, .. }] if children.len() == 1
            ),
            "{entries:?}"
        );
        assert!(reader.filling.is_empty());
        assert_eq!(reader.slow.len(), 1, "{:?}", reader.slow);
        assert_eq!(reader.slow[0].0, "Open with");
        assert!(reader.slow[0].1 >= 100, "{:?}", reader.slow);

        // Known to be slow: not asked, left to fill right after.
        let defer = ["Open with".to_owned()];
        let mut reader = Reader::new(&menu, 0);
        reader.defer = &defer;
        let started = std::time::Instant::now();
        let entries = reader.read_menu(*top, 0);
        let took = started.elapsed();
        assert!(took < SLOW_TO_FILL, "{took:?}");
        assert!(
            matches!(
                &entries[..],
                [ShellMenuEntry::Submenu { children, lazy: Some(0), .. }] if children.is_empty()
            ),
            "{entries:?}"
        );
        assert_eq!(reader.filling, [(0, "Open with".to_owned())]);
        assert!(reader.slow.is_empty());
        assert!(reader.partial);
    }

    fn popup() -> HMENU {
        // SAFETY: an empty menu, destroyed with its parent (or leaked by the test).
        unsafe { CreatePopupMenu() }.unwrap()
    }

    fn add_submenu(parent: HMENU, label: PCWSTR) -> HMENU {
        use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, MF_POPUP};
        let sub = popup();
        // SAFETY: both menus are valid; the parent takes the submenu.
        unsafe { AppendMenuW(parent, MF_POPUP, sub.0 as usize, label) }.unwrap();
        sub
    }

    fn add_owner_drawn(menu: HMENU) {
        use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, MF_OWNERDRAW};
        // SAFETY: valid menu; an owner-drawn item has no text, only its item data (none here).
        unsafe { AppendMenuW(menu, MF_OWNERDRAW, 9, PCWSTR::null()) }.unwrap();
    }

    /// A submenu with no items at all is kept to fill on opening; one with items but none readable
    /// yet (a placeholder, or owner-drawn) isn't waited for, and is filled right after the menu is
    /// in (#278: it held the whole menu up 1.5 s). One whose items can never be read (submenus
    /// past the depth limit) is dropped.
    #[test]
    fn only_submenus_with_no_items_wait_for_opening() {
        let menu: IContextMenu = Stub.into();
        // SAFETY: made here; Owned destroys it, its submenus too, once.
        let top = unsafe { Owned::new(popup()) };
        add_submenu(*top, w!("Empty"));
        add_owner_drawn(add_submenu(*top, w!("Owner drawn")));
        // Four levels down: past MAX_DEPTH, so the innermost can't be read.
        let mut deep = add_submenu(*top, w!("Deep"));
        for _ in 0..MAX_DEPTH {
            deep = add_submenu(deep, w!("Deeper"));
        }
        let mut reader = Reader::new(&menu, 0);
        let entries = reader.read_menu(*top, 0);
        let shape: Vec<(String, Option<u32>)> = entries
            .iter()
            .filter_map(|e| match e {
                ShellMenuEntry::Submenu { label, lazy, .. } => Some((label.clone(), *lazy)),
                _ => None,
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("Empty".to_owned(), Some(0)),
                ("Owner drawn".to_owned(), Some(1))
            ]
        );
        assert_eq!(reader.lazy.len(), 2);
        assert_eq!(reader.filling, [(1, "Owner drawn".to_owned())]);
        assert!(reader.partial);
    }

    /// A submenu filled as it opens that stays without a single item isn't waited for long.
    #[test]
    fn an_opened_submenu_with_no_items_is_given_up_soon() {
        let menu: IContextMenu = Stub.into();
        // SAFETY: made here; Owned destroys it, its submenus too, once.
        let top = unsafe { Owned::new(popup()) };
        let sub = add_submenu(*top, w!("Empty"));
        let started = std::time::Instant::now();
        init_submenu(&menu, sub, 0, true);
        let took = started.elapsed();
        assert!(took < Duration::from_millis(800), "{took:?}");
    }

    /// A command picked (or the menu closed) while a submenu is being filled goes first: the
    /// fill stops waiting for its extension, and the next request taken is the command, ahead of
    /// fills asked before it.
    #[test]
    fn commands_go_ahead_of_submenu_fills() {
        let (tx, rx) = flume::unbounded();
        INBOX.with(|inbox| inbox.borrow_mut().rx = Some(rx));
        let fill = |index| {
            let (done, _) = flume::bounded(1);
            Request::FillSubmenu {
                session: 1,
                index,
                done,
            }
        };
        tx.send(fill(0)).unwrap();
        tx.send(fill(1)).unwrap();
        assert!(!urgent_waiting(), "only fills");
        tx.send(Request::Release(1)).unwrap();
        tx.send(fill(2)).unwrap();
        assert!(urgent_waiting());

        // A fill under way (its extension keeps a placeholder, so it would wait 1.5 s) ends now.
        let menu: IContextMenu = Stub.into();
        // SAFETY: made here; Owned destroys it, its submenus too, once.
        let top = unsafe { Owned::new(popup()) };
        let sub = add_submenu(*top, w!("Slow"));
        add_owner_drawn(sub);
        let started = std::time::Instant::now();
        init_submenu(&menu, sub, 0, true);
        let took = started.elapsed();
        assert!(took < Duration::from_millis(300), "{took:?}");
        drop(top);

        let order: Vec<String> =
            std::iter::from_fn(|| match INBOX.with(|i| i.borrow_mut().next()) {
                Next::Handle(Request::Release(s)) => Some(format!("release {s}")),
                Next::Handle(Request::FillSubmenu { index, .. }) => Some(format!("fill {index}")),
                Next::Handle(_) => Some("other".to_owned()),
                Next::Idle | Next::Gone => None,
            })
            .collect();
        assert_eq!(order, ["release 1", "fill 0", "fill 1", "fill 2"]);
        drop(tx);
        assert!(matches!(INBOX.with(|i| i.borrow_mut().next()), Next::Gone));
    }

    /// With nothing asked, the menu thread waits without waking (it used to poll every 30 ms),
    /// and a request still gets an answer right away.
    #[test]
    fn the_menu_thread_sleeps_until_asked() {
        flush_clipboard();
        let before = WAKES.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(600));
        let idle = WAKES.load(Ordering::Relaxed) - before;
        assert!(idle <= 2, "woke {idle} times in 600 ms with nothing to do");
        let asked = std::time::Instant::now();
        flush_clipboard();
        assert!(
            asked.elapsed() < Duration::from_millis(500),
            "{:?}",
            asked.elapsed()
        );
    }

    /// A registry command of a class that isn't there: read with its name for a label, and run
    /// without anything starting.
    fn harmless() -> MenuHandler {
        MenuHandler {
            key: "ArkeNoSuchClass.1877".to_owned(),
            clsid: String::new(),
            name: "nothing".to_owned(),
            kind: HandlerKind::Verb { extended: false },
            parent: None,
        }
    }

    /// Waits until `count` threads wait for an extension's menu to read.
    fn wait_idle(count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while IDLE.lock().len() != count {
            assert!(Instant::now() < deadline, "{} idle", IDLE.lock().len());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// #2436: the threads that read single extensions' menus, and their windows, are used again
    /// for the next menu; there are as many as are held at once. One whose extension hangs is out
    /// of use alone, one that ran a command stays with it, and one that failed to read is used
    /// again.
    #[test]
    fn the_next_menu_makes_no_new_windows() {
        let tmp_dir = crate::windows::long_tempdir("arke-pool-");
        let file = tmp_dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let paths = [file];
        let made = || WINDOWS_MADE.load(Ordering::Relaxed);
        let read = |group| query_handler(&paths, false, false, &harmless(), group).unwrap();

        let first: Vec<ShellMenu> = (0..3).map(|_| read(1)).collect();
        assert_eq!(made(), 3, "each has its own thread");
        for menu in &first {
            release(menu.session);
        }
        wait_idle(3);
        // The next menu, then one that opens while it is still held: the older one is let go of.
        let second: Vec<ShellMenu> = (0..3).map(|_| read(2)).collect();
        assert_eq!((made(), IDLE.lock().len()), (3, 0));
        release_parts_before(3);
        wait_idle(3);
        assert!(take_part(second[0].session).is_none());

        // An extension that can't be loaded: its thread is as good as before.
        let missing = MenuHandler {
            clsid: "{5B9C0E0A-2436-4C1E-9F0B-000000000000}".to_owned(),
            kind: HandlerKind::Extension,
            ..harmless()
        };
        query_handler(&paths, false, false, &missing, 3).unwrap_err();
        wait_idle(3);

        // One hangs while its menu is let go of. The others go on, and it comes back if it does.
        let stuck = read(3);
        let (go_on, until) = flume::bounded(0);
        let part = take_part(stuck.session).unwrap();
        part.thread.send(Request::Hang(until)).unwrap();
        part.thread.retire(part.session);
        for group in 4..8 {
            release(read(group).session);
            wait_idle(2);
        }
        assert_eq!(made(), 3);
        drop(go_on);
        wait_idle(3);

        // A command ran: the thread is no longer one of them.
        let ran = read(8);
        let id = match ran.entries.first() {
            Some(ShellMenuEntry::Item { id, .. }) => *id,
            other => panic!("{other:?}"),
        };
        invoke(ran.session, id, (0, 0), None).unwrap_err();
        assert_eq!(IDLE.lock().len(), 2);
        let held: Vec<ShellMenu> = (0..3).map(|_| read(9)).collect();
        assert_eq!((held.len(), made()), (3, 4), "one in its place");
    }

    /// #2394: a menu read only to load its extensions hangs. Left, it doesn't hold the next menu
    /// up, and what it had still comes if it does go on. (Neither item is there: no extension of
    /// this computer is loaded.)
    #[test]
    fn a_warm_up_that_hangs_can_be_left() {
        let tmp_dir = crate::windows::long_tempdir("arke-warm-");
        let missing = tmp_dir.path().join("missing.txt");
        let (go_on, until) = flume::bounded(0);
        menu_thread().unwrap().send(Request::Hang(until)).unwrap();
        let warming = warm(&missing, false).unwrap();
        leave_warming();
        query(std::slice::from_ref(&missing), false, false).unwrap_err();
        assert!(warming.is_empty(), "the one left is still held up");
        drop(go_on);
        warming
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap_err();
    }

    /// A thread an extension left without its window, or without its apartment, reads no other
    /// extension's menu.
    #[test]
    fn a_thread_an_extension_broke_is_not_used_again() {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        std::thread::spawn(|| {
            // SAFETY: undone below.
            unsafe { OleInitialize(None) }.unwrap();
            let window = create_owner_window().unwrap();
            assert!(can_read_again(window));
            // Another thread keeps the process's multithreaded apartment up, as in the menu host.
            let (go_on, until) = flume::bounded::<()>(0);
            let (up, is_up) = flume::bounded::<()>(0);
            let other = std::thread::spawn(move || {
                // SAFETY: undone below.
                unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
                drop(up);
                let _ = until.recv();
                // SAFETY: pairs with the call above.
                unsafe { CoUninitialize() };
            });
            let _ = is_up.recv();
            // SAFETY: pairs with the initialization above, one too many for an extension.
            unsafe { OleUninitialize() };
            assert!(!can_read_again(window), "its apartment is gone");
            // SAFETY: as at the start.
            unsafe { OleInitialize(None) }.unwrap();
            assert!(can_read_again(window));
            // SAFETY: made on this thread.
            unsafe { DestroyWindow(window) }.unwrap();
            assert!(!can_read_again(window), "its window is gone");
            // SAFETY: pairs with the initialization above.
            unsafe { OleUninitialize() };
            drop(go_on);
            other.join().unwrap();
        })
        .join()
        .unwrap();
    }

    /// A single extension's menu thread that ran a command stays once nothing can be asked of it
    /// anymore, pumping messages for what the command goes on doing: a "Send to" target reads
    /// the items through it after the drop, and found them gone with the thread (#1877). One that
    /// ran nothing ends.
    #[test]
    fn a_menu_thread_that_ran_a_command_outlives_its_queue() {
        let tmp_dir = crate::windows::long_tempdir("arke-ran-");
        let file = tmp_dir.path().join("ran.txt");
        std::fs::write(&file, "x").unwrap();
        let handler = harmless();
        let start = || {
            // SAFETY: an unnamed auto-reset event.
            let wake = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.unwrap();
            // SAFETY: just made, held by nothing else; closed once both sides let go of it.
            let wake = Arc::new(WakeEvent(unsafe { Owned::new(wake) }));
            let (tx, rx) = flume::unbounded();
            let thread_wake = Arc::clone(&wake);
            let thread = std::thread::spawn(move || run(&rx, &thread_wake));
            (MenuThread { tx, wake }, thread)
        };
        let read = |menu: &MenuThread| {
            let (done, result) = flume::bounded(1);
            menu.send(Request::QueryHandler {
                paths: vec![file.clone()],
                background: false,
                extended: false,
                handler: handler.clone(),
                done,
            })
            .unwrap();
            result.recv().unwrap().unwrap()
        };
        // Its queue let go of, and the thread woken to find it gone.
        let let_go = |menu: MenuThread| {
            let wake = Arc::clone(&menu.wake);
            drop(menu);
            // SAFETY: the event lives as long as `wake`.
            unsafe { SetEvent(*wake.0) }.unwrap();
        };

        let (ran, ran_thread) = start();
        let shown = read(&ran);
        let id = match shown.entries.first() {
            Some(ShellMenuEntry::Item { id, .. }) => *id,
            other => panic!("{other:?}"),
        };
        let (done, result) = flume::bounded(1);
        ran.send(Request::Invoke {
            session: shown.session,
            id,
            client_point: (0, 0),
            owner: None,
            done,
        })
        .unwrap();
        assert!(result.recv().unwrap().is_err(), "the class isn't there");
        let_go(ran);

        let (idle, idle_thread) = start();
        read(&idle);
        let_go(idle);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !idle_thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(idle_thread.is_finished(), "a thread that ran nothing ends");
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !ran_thread.is_finished(),
            "a thread that ran a command stays"
        );
    }
}
