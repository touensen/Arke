// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Open folders in Arke": shows folders opened from anywhere in Arke instead of File Explorer.
//!
//! This is the net for what the folder handler registration (`folder_handler.rs`) cannot reach:
//! `explorer.exe /select,...` and any program that opens a File Explorer window directly. Folder
//! opens through the shell (double click, Win+E, "Show in folder" of browsers and editors) go to Arke
//! through the registration and never create an Explorer window. Windows that Arke itself sent to
//! Explorer (`arke.exe` as the folder handler hands everything it can't show to `explorer.exe`) are
//! never taken back: both sides decide with the same `core::takeover::classify`.
//!
//! No registry and no injection: documented shell automation, plus one out-of-context WinEvent hook
//! (Windows posts the events to Arke's own thread; no code is loaded into other processes).
//! - `CLSID_ShellWindows` (`IShellWindows`) is the shell's list of open Explorer windows; its
//!   `DShellWindowsEvents::WindowRegistered` event says when a new one appears.
//! - A new top-level `CabinetWClass` window (its `HWND` wasn't seen before; Windows 11 tabs share
//!   their window's handle, so tabs in a window the user is already using are never touched) is
//!   read through `IShellBrowser` -> `IFolderView2`: the folder's parsing name and its selection.
//! - `core::takeover::classify` decides whether Arke can show that folder. If so the window is
//!   hidden, Arke opens the folder (with the selection) and only then the Explorer window is closed
//!   with `IWebBrowser2::Quit`. Anything else is never touched.
//!
//! The early path (#285) keeps that window from showing at all. `explorer.exe <folder>` is a short
//! launcher that hands the request to the shell and exits; the shell's window shows 0.6–0.8 s after
//! the launcher started, but the launcher makes its first window (COM's) about 60 ms in. The hook
//! (`EVENT_OBJECT_CREATE`) sees that window. Each process is judged once, at its first window, and
//! never again while it runs ([`takeover::Judged`]; a handle kept for each stops its id from being
//! reused meanwhile): the image is checked, and for `<Windows>\explorer.exe` started after the hook
//! was set its command line is read (`core::takeover::parse_explorer_args`, `launch_target`: the
//! same answers `classify` gives for the window). When the watcher would take that window, the
//! launcher is ended at once, before it hands over (ending it up to 200–300 ms in never left a
//! window), and Arke opens the folder in a tab it marks. If it had handed over already, the window
//! still comes; the watcher takes it as usual, and Arke shows it in the marked tab as long as that
//! tab still shows the folder (with the window's selection), instead of a second one. Never touched:
//! the shell itself, `explorer.exe` without arguments, File Explorer processes that were running
//! before the hook or were left alone once (they may show windows themselves), launchers Arke
//! started or gave a folder back to, launchers above Arke's integrity level, and everything the
//! watcher leaves alone. `ARKE_EARLY_TAKEOVER=0` turns it off.
//!
//! A launcher the early path can't end (one above Arke's integrity level, such as one a program
//! running as administrator started) still hands its folder to the shell. The window that brings is
//! hidden the moment it shows instead of when the watcher gets to it (#2253): the launcher's target
//! is expected for [`VIEW_TIMEOUT`], and an out-of-context `EVENT_OBJECT_SHOW` hook, set only while
//! one is expected, hides the next `CabinetWClass` window that shows. The watcher then decides it
//! as any other window and shows it again whenever it leaves it to File Explorer.
//!
//! The shell's own process is watched for its hidden helper windows being shown (#2324): where the
//! taskbar's File Explorer icon opens Arke through the folder verb, the shell was seen showing one of
//! them in place of the File Explorer window it didn't get (`MS_WebcheckMonitor`, or an empty
//! Progress window). One that is never shown on purpose is hidden again; the Progress window, which
//! the shell shows on purpose while files are copied, is only logged.
//!
//! Only local drives are looked at on the takeover thread. A network folder (`\\server\share`,
//! `\\wsl$`, a mapped drive) could keep it waiting on the server for longer than the launcher takes
//! to hand over, so it is taken without looking ([`OnDisk::Network`]): the launcher is ended and the
//! request says it is unchecked. Arke then looks at it off the UI thread and opens it only if it is
//! a folder and the request is still awaited; anything else (missing, a file, an unreachable server,
//! credentials needed) is answered `false`, and the folder goes back to File Explorer, which shows
//! its own prompt or error. No answer within [`OPEN_TIMEOUT`] counts as a failure for these, too.
//!
//! Left alone: File Explorer opened on purpose (a window at Home or This PC: the taskbar, Start or a
//! bare `explorer.exe`), windows opened while Shift is held, windows of elevated processes, windows Arke
//! itself asked Explorer for ("Show in File Explorer", see [`note_reveal`]), and every folder Arke
//! cannot show (Control Panel, Network, phones, search results, ...).
//!
//! Everything runs on one dedicated STA thread with a message loop (COM and WinEvent events arrive
//! through it). `ARKE_TAKEOVER_TEST_ROOT` restricts the takeover to folders inside that directory,
//! so live checks never touch the tester's own Explorer windows.

use std::cell::RefCell;
use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use arke_core::takeover::{self, Bypass, OnDisk, ShellAttrs, Target};
use parking_lot::Mutex;
use windows::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows::Win32::Foundation::{
    FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, NTSTATUS, UNICODE_STRING, WAIT_FAILED,
    WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IConnectionPointContainer, IDispatch_Impl,
    IServiceProvider,
};
use windows::Win32::System::Com::{DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, ITypeInfo};
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_STREAM};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetExitCodeProcess, GetProcessTimes, INFINITE,
    OpenProcess, OpenProcessToken, PROCESS_BASIC_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, RegisterWaitForSingleObject, TerminateProcess, UnregisterWaitEx,
    WT_EXECUTEONLYONCE, WaitForSingleObject,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::Shell::{
    DShellWindowsEvents, DShellWindowsEvents_Impl, IFolderView2, IPersistFolder2, IShellBrowser,
    IShellItem, IShellWindows, IWebBrowser2, PathCreateFromUrlAlloc, SHCreateItemFromIDList,
    SID_STopLevelBrowser, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, FindWindowW, GW_HWNDNEXT,
    GetClassNameW, GetForegroundWindow, GetMessageW, GetShellWindow, GetWindow,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer, MSG, OBJID_WINDOW,
    PostThreadMessageW, SW_HIDE, SW_SHOWNA, SetTimer, ShowWindowAsync, TranslateMessage,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_NULL, WM_QUIT, WM_TIMER,
};
use windows::core::{GUID, Interface, Owned, PCWSTR, PWSTR, implement};

use super::to_explorer::ItemId;
use crate::error::PlatformError;
use crate::takeover::OpenRequest;

/// The class of File Explorer's windows.
pub(super) const EXPLORER_CLASS: &str = "CabinetWClass";

/// How long a new window may take to show its first folder before it is given up on.
const VIEW_TIMEOUT: Duration = Duration::from_secs(3);
/// How long to wait for a selection ("Show in folder" sets it right after navigating).
const SELECTION_WAIT: Duration = Duration::from_millis(300);
/// How long Arke has to open its window before Explorer's is shown again.
const OPEN_TIMEOUT: Duration = Duration::from_millis(2500);
/// Poll interval while a new window is being examined.
const FAST_TICK_MS: u32 = 10;
/// Safety net in case an event is missed or the shell's window list went away.
const SLOW_TICK_MS: u32 = 2000;
/// After `WindowRegistered`, how long to keep looking on the fast timer: the event comes before
/// the new window is in the shell's list, and waiting for the slow scan left it on screen for up
/// to two seconds (#285).
const REGISTERED_LOOK: Duration = Duration::from_secs(2);

/// Folders Arke itself handed to Explorer.
static BYPASS: LazyLock<Mutex<Bypass>> = LazyLock::new(|| Mutex::new(Bypass::default()));

/// Drives Arke handed to File Explorer (a blank disc to burn, #470).
static HANDOFF: LazyLock<Mutex<takeover::DriveHandoff>> =
    LazyLock::new(|| Mutex::new(takeover::DriveHandoff::default()));

/// When a folder last came to Arke through the folder verb ([`note_folder_request`]), for the log
/// line of a hidden shell window shown after it (#2324).
static LAST_FOLDER_REQUEST: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(Mutex::default);

/// A folder came to Arke through the folder verb (the shell, or a program, asked for it). Only
/// noted for the log: the line of a hidden shell window shown next says how long after it was.
pub fn note_folder_request() {
    *LAST_FOLDER_REQUEST.lock() = Some(Instant::now());
}

/// Hands the drive at `root` to File Explorer (a blank disc to burn, #470): while File Explorer
/// keeps opening folders on it, none is taken over or opened in Arke.
pub fn hand_drive_to_explorer(root: &Path) {
    HANDOFF.lock().add(root, Instant::now());
}

/// Whether `path` is on a drive handed to File Explorer ([`hand_drive_to_explorer`]); asking
/// keeps it handed over a while longer.
pub fn handed_to_explorer(path: &Path) -> bool {
    HANDOFF.lock().covers(path, Instant::now())
}

/// Arke is about to open `path` in Explorer ("Show in File Explorer"); that window is not taken
/// over.
pub(crate) fn note_reveal(path: &Path, select: bool) {
    // Servers and archives never reach Explorer (the remote shell refuses them first); keep them
    // out anyway.
    if arke_core::site::off_disk(path) {
        return;
    }
    BYPASS.lock().add(path, select, Instant::now());
}

/// The user opens the archive `path` with a program picked in Arke, which may be File Explorer:
/// its window on the archive isn't taken back.
pub fn note_archive_opened(path: &Path) {
    if let Some(place) = arke_core::archive_path::ArchivePath::new(path, "") {
        BYPASS.lock().add(&place.to_path(), false, Instant::now());
    }
}

/// The running watcher; dropping it (or [`Watcher::stop`]) ends the thread.
pub struct Watcher {
    thread_id: Arc<AtomicU32>,
    stopped: Arc<AtomicBool>,
}

impl Watcher {
    /// Starts watching on a new thread. Requests arrive on `tx`.
    pub fn start(tx: flume::Sender<OpenRequest>) -> Option<Self> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let (id, flag) = (Arc::clone(&thread_id), Arc::clone(&stopped));
        std::thread::Builder::new()
            .name("takeover".into())
            .spawn(move || run(&tx, &id, &flag))
            .ok()?;
        Some(Self { thread_id, stopped })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let id = self.thread_id.load(Ordering::SeqCst);
        if id != 0 {
            // Ignored: it fails only once the thread has ended, which leaves nothing to stop.
            // SAFETY: posts WM_QUIT to our own watcher thread, which exits its message loop.
            let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// Receives `WindowRegistered` and only notes it; the message loop does the work. COM calls it
/// from inside `GetMessageW`, which then keeps waiting, so it also posts a message to wake the
/// loop: otherwise the note was only seen at the next slow tick, up to two seconds later, with
/// the Explorer window on screen all that time (#285).
#[expect(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "code generated by #[implement]"
)]
mod sink {
    use super::{
        AtomicBool, DISPATCH_FLAGS, DISPPARAMS, DShellWindowsEvents, DShellWindowsEvents_Impl,
        EXCEPINFO, GUID, IDispatch_Impl, ITypeInfo, Ordering, PCWSTR, VARIANT, implement,
    };
    use std::sync::Arc;
    use windows::Win32::Foundation::E_NOTIMPL;

    /// `DISPID_WINDOWREGISTERED`.
    const WINDOW_REGISTERED: i32 = 200;

    #[implement(DShellWindowsEvents)]
    pub(super) struct Sink {
        pub(super) registered: Arc<AtomicBool>,
        /// The watching thread, woken when a window is registered.
        pub(super) thread: u32,
    }

    impl DShellWindowsEvents_Impl for Sink_Impl {}

    impl IDispatch_Impl for Sink_Impl {
        fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
            Ok(0)
        }

        fn GetTypeInfo(&self, _: u32, _: u32) -> windows::core::Result<ITypeInfo> {
            Err(E_NOTIMPL.into())
        }

        fn GetIDsOfNames(
            &self,
            _: *const GUID,
            _: *const PCWSTR,
            _: u32,
            _: u32,
            _: *mut i32,
        ) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn Invoke(
            &self,
            dispid: i32,
            _: *const GUID,
            _: u32,
            _: DISPATCH_FLAGS,
            _: *const DISPPARAMS,
            _: *mut VARIANT,
            _: *mut EXCEPINFO,
            _: *mut u32,
        ) -> windows::core::Result<()> {
            if dispid == WINDOW_REGISTERED {
                self.registered.store(true, Ordering::SeqCst);
                // Ignored: only a wake-up; the slow timer sees the note if it is lost.
                // SAFETY: posts an empty message to the watching thread's queue.
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                        self.thread,
                        windows::Win32::UI::WindowsAndMessaging::WM_NULL,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    )
                };
            }
            Ok(())
        }
    }
}

/// A new Explorer window being examined.
struct Candidate {
    hwnd: isize,
    browser: IWebBrowser2,
    first_seen: Instant,
    /// Shift was down when the window appeared.
    shift: bool,
    stage: Stage,
}

enum Stage {
    /// Waiting for the first folder to show.
    Looking,
    /// Taken-over folder known; Explorer's window hidden; waiting for a selection.
    Selecting {
        target: Target,
        /// When the window's real folder showed up (the selection wait starts then); `None` while
        /// the decision rests on the navigation URL alone.
        view_ready: Option<Instant>,
        hidden_after: Duration,
    },
    /// Arke was asked to open it; waiting for the answer.
    Opening {
        reply: flume::Receiver<bool>,
        /// The request's [`OpenRequest::explorer_kept`]: set when the wait is given up.
        kept: Arc<AtomicBool>,
        since: Instant,
        shown: Duration,
        selected: usize,
    },
}

struct Watch {
    windows: IShellWindows,
    seen: HashSet<isize>,
    /// How many tabs the Explorer windows had at the last scan: more without a new window means a
    /// tab opened in a window already open, which is never taken over, only logged (#1336).
    tabs: usize,
    candidates: Vec<Candidate>,
    tx: flume::Sender<OpenRequest>,
    test_root: Option<PathBuf>,
    fast_timer: usize,
    /// A window was registered and isn't in the list yet: scan on the fast timer until then.
    looking_until: Option<Instant>,
}

fn run(tx: &flume::Sender<OpenRequest>, thread_id: &AtomicU32, stopped: &AtomicBool) {
    log::info!("takeover: thread started");
    // SAFETY: first COM call on this thread; paired with CoUninitialize below when it succeeds.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    thread_id.store(
        // SAFETY: plain Win32 call.
        unsafe { GetCurrentThreadId() },
        Ordering::SeqCst,
    );
    if stopped.load(Ordering::SeqCst) {
        // Stopped before the id was published; nobody will post WM_QUIT.
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        return;
    }
    let registered = Arc::new(AtomicBool::new(false));
    let test_root = std::env::var_os("ARKE_TAKEOVER_TEST_ROOT").map(PathBuf::from);
    let mut connection = connect(&registered);
    let Some((windows, _)) = connection.as_ref() else {
        log::warn!("takeover: cannot reach the shell's window list, not watching");
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        return;
    };
    let mut watch = Watch {
        windows: windows.clone(),
        seen: HashSet::new(),
        tabs: 0,
        candidates: Vec::new(),
        tx: tx.clone(),
        test_root,
        fast_timer: 0,
        looking_until: None,
    };
    watch.seed();
    let early = start_early(tx, watch.test_root.clone());
    let mut shell_shows = None;
    follow_shell(&mut shell_shows);
    // SAFETY: a thread timer (no window): WM_TIMER arrives in this thread's queue.
    let slow_timer = unsafe { SetTimer(None, 0, SLOW_TICK_MS, None) };
    log::info!(
        "takeover: watching ({} Explorer windows already open{})",
        watch.seen.len(),
        watch
            .test_root
            .as_ref()
            .map_or(String::new(), |r| format!(", test root {}", r.display()))
    );

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out pointer; blocks until a message arrives.
        let got = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if got.0 <= 0 {
            break;
        }
        let is_slow = msg.message == WM_TIMER && msg.hwnd.0.is_null() && msg.wParam.0 == slow_timer;
        if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
            if is_slow {
                if watch.scan().is_err() {
                    // The shell's list went away (Explorer restarted): connect again.
                    connection = connect(&registered);
                    if let Some((windows, _)) = connection.as_ref() {
                        watch.windows = windows.clone();
                    }
                }
                // A restarted shell is a new process: its windows need a hook of their own.
                follow_shell(&mut shell_shows);
            } else {
                watch.look();
                watch.step();
                poll_early();
            }
        } else if msg.message == WM_PROCESS_EXITED && msg.hwnd.0.is_null() {
            forget_exited(msg.wParam.0 as u32);
        } else {
            // Ignored: the answer says whether a character message was made, not an error.
            // SAFETY: msg came from GetMessageW.
            let _ = unsafe { TranslateMessage(&raw const msg) };
            // SAFETY: as above.
            unsafe { DispatchMessageW(&raw const msg) };
        }
        if registered.swap(false, Ordering::SeqCst) {
            watch.looking_until = Some(Instant::now() + REGISTERED_LOOK);
            watch.look();
        }
        watch.update_timer();
    }
    // Anything still hidden goes back to the user.
    for c in watch.candidates.drain(..) {
        if !matches!(c.stage, Stage::Looking) {
            // Ignored: a window that is gone has nothing to show, and there is nothing else to
            // try for one that is still there.
            // SAFETY: asynchronous post to a window handle; harmless if it is gone.
            let _ = unsafe { ShowWindowAsync(HWND(c.hwnd as *mut _), SW_SHOWNA) };
        }
    }
    // So does every window hidden as it showed that the watcher hasn't decided yet.
    for hwnd in take_all_pre_hidden() {
        log::info!("takeover: stopping, showing window {hwnd:x} hidden as it showed again");
        // SAFETY: asynchronous post to a window handle; harmless if it is gone.
        let _ = unsafe { ShowWindowAsync(HWND(hwnd as *mut _), SW_SHOWNA) };
    }
    drop(shell_shows);
    // Ignored, both: this thread is ending, and a timer that is already gone needs no killing.
    // Unadvising happens as `connection` drops.
    // SAFETY: kills a timer created above.
    let _ = unsafe { KillTimer(None, slow_timer) };
    if watch.fast_timer != 0 {
        // SAFETY: as above.
        let _ = unsafe { KillTimer(None, watch.fast_timer) };
    }
    drop(early);
    drop(connection);
    log::info!("takeover: stopped");
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

/// The shell's window list and the event subscription (unsubscribed on drop).
struct Subscription {
    point: windows::Win32::System::Com::IConnectionPoint,
    cookie: u32,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // Ignored: it fails when the shell's window list is gone (Explorer restarted), which ends
        // the subscription anyway.
        // SAFETY: cookie came from Advise on this connection point.
        let _ = unsafe { self.point.Unadvise(self.cookie) };
    }
}

fn connect(registered: &Arc<AtomicBool>) -> Option<(IShellWindows, Option<Subscription>)> {
    // SAFETY: standard COM activation of the shell's window list in the user's own session.
    let windows: IShellWindows =
        unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER) }.ok()?;
    let subscription = (|| {
        let container: IConnectionPointContainer = windows.cast().ok()?;
        // SAFETY: valid interface pointers; the sink lives as long as the subscription.
        let point = unsafe { container.FindConnectionPoint(&DShellWindowsEvents::IID) }.ok()?;
        let sink: DShellWindowsEvents = sink::Sink {
            registered: Arc::clone(registered),
            // SAFETY: plain Win32 call; this is the watching thread.
            thread: unsafe { GetCurrentThreadId() },
        }
        .into();
        // SAFETY: see above.
        let cookie = unsafe { point.Advise(&sink) }.ok()?;
        Some(Subscription { point, cookie })
    })();
    if subscription.is_none() {
        log::warn!("takeover: no window events, falling back to polling");
    }
    Some((windows, subscription))
}

/// The File Explorer windows in the shell's list, with their handles: one entry per tab.
pub(super) fn explorer_windows(windows: &IShellWindows) -> Vec<(isize, IWebBrowser2)> {
    let mut out = Vec::new();
    // SAFETY: a valid interface pointer.
    let count = unsafe { windows.Count() }.unwrap_or(0);
    for ix in 0..count {
        let index = VARIANT::from(ix);
        // SAFETY: as above; the item is an owned COM object.
        let Ok(item) = (unsafe { windows.Item(&index) }) else {
            continue;
        };
        let Ok(browser) = item.cast::<IWebBrowser2>() else {
            continue;
        };
        // SAFETY: a valid interface pointer.
        let Ok(raw) = (unsafe { browser.HWND() }) else {
            continue;
        };
        let hwnd = raw.0;
        if class_name(HWND(hwnd as *mut _)) == EXPLORER_CLASS {
            out.push((hwnd, browser));
        }
    }
    out
}

/// The class of a window; empty for one that is gone.
pub(super) fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: buf is valid and writable for the call.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(len).unwrap_or(0)])
}

/// Whether the window belongs to a process above Arke's integrity level (an elevated File Explorer
/// next to a normal Arke), or one that can't be inspected: not ours to touch. With UAC turned off
/// every program, Arke included, runs at the same high level, and those windows are Arke's (#343).
fn above_us(hwnd: HWND) -> bool {
    let (theirs, ours) = levels(window_pid(hwnd));
    leaves_to_explorer(theirs, ours)
}

/// The process that owns `hwnd`; 0 for a window that is gone.
fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    pid
}

/// The integrity levels of process `pid` and of Arke, `None` where one can't be read.
fn levels(pid: u32) -> (Option<u32>, Option<u32>) {
    // SAFETY: opens a query-only handle, closed by the Owned below.
    let theirs = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(process) => {
            // SAFETY: OpenProcess just opened this handle for us; Owned closes it once.
            let process = unsafe { Owned::new(process) };
            integrity_level(*process)
        }
        Err(_) => None,
    };
    // SAFETY: the pseudo handle of this process needs no closing.
    let ours = integrity_level(unsafe { windows::Win32::System::Threading::GetCurrentProcess() });
    (theirs, ours)
}

/// The program in use before `opened` came up, for the log line of a Win+E that went to File
/// Explorer (`e_hook::refresh`): whether it runs above Arke's level, where Windows passes none of
/// its keys to Arke's hook, and then its file name, so a report says which program it was
/// (#1410). Only then: the programs in use at Arke's level are nobody else's business.
fn describe_used_before(opened: HWND) -> super::e_hook::UsedBefore {
    let Some(window) = used_before(opened) else {
        return super::e_hook::UsedBefore {
            above: false,
            text: used_before_text(None, None),
        };
    };
    let pid = window_pid(window);
    let (theirs, ours) = levels(pid);
    let above = leaves_to_explorer(theirs, ours);
    let exe = if above {
        super::inuse::exe_name(pid)
    } else {
        None
    };
    super::e_hook::UsedBefore {
        above,
        text: used_before_text(Some((theirs, ours)), exe.as_deref()),
    }
}

/// The words of [`describe_used_before`]: `found` are the program's and Arke's integrity levels
/// (`None` when no program was found), `exe` its file name.
fn used_before_text(found: Option<(Option<u32>, Option<u32>)>, exe: Option<&str>) -> String {
    let named = exe.map_or_else(String::new, |exe| format!(" ({exe})"));
    match found {
        None => "no program in use before found".to_owned(),
        Some((theirs, ours)) if !leaves_to_explorer(theirs, ours) => {
            "program in use before not above Arke's level".to_owned()
        }
        Some((Some(_), Some(_))) => format!("program in use before{named} above Arke's level"),
        Some(_) => {
            format!("program in use before{named} of a level Arke can't read, counted as above")
        }
    }
}

/// The log line of a File Explorer launcher the early path leaves because it runs above Arke's
/// integrity level (Arke can't end it then). `levels` are the launcher's and Arke's as read (`None`
/// where one can't be), `parent` the file name of the program that started it and whether that is
/// the shell, `takes` whether Arke would have taken its window otherwise. A launcher above Arke's
/// level comes from a program running as administrator, or from a shell that does; which one tells
/// a report whether anything but File Explorer's own window was lost.
fn launcher_above_text(
    levels: (Option<u32>, Option<u32>),
    parent: Option<(&str, bool)>,
    takes: bool,
) -> String {
    let level = match levels {
        (Some(theirs), Some(ours)) => {
            format!("launcher above Arke's integrity level ({theirs:#x}, Arke {ours:#x})")
        }
        _ => "launcher of an integrity level Arke can't read, counted as above".to_owned(),
    };
    let parent = match parent {
        Some((name, true)) => format!("started by {name} (the shell)"),
        Some((name, false)) => format!("started by {name}"),
        None => "started by a program Arke can't name".to_owned(),
    };
    let what = if takes {
        "Arke would have taken its folder"
    } else {
        "a place Arke leaves to File Explorer anyway"
    };
    format!("{level}, {parent}; {what}, leaving it")
}

/// The window in use before `opened` came up: the foreground window while `opened` isn't it yet,
/// otherwise the next one the user can see below it.
fn used_before(opened: HWND) -> Option<HWND> {
    // SAFETY: plain Win32 call without pointers.
    let front = unsafe { GetForegroundWindow() };
    if front != opened && !front.is_invalid() {
        return Some(front);
    }
    let mut window = opened;
    // Bounded: the order can change while it is walked.
    for _ in 0..512 {
        // SAFETY: GetWindow fails on a window that is gone; no pointers.
        window = unsafe { GetWindow(window, GW_HWNDNEXT) }.ok()?;
        // SAFETY: plain Win32 call without pointers.
        if unsafe { IsWindowVisible(window) }.as_bool() && !cloaked(window) {
            return Some(window);
        }
    }
    None
}

/// Whether Windows keeps the window off the screen though it counts as visible (a suspended Store
/// app, another virtual desktop).
fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    // SAFETY: value is a valid u32 out buffer of the size passed.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut value).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_ok() && value != 0
}

/// Unknown levels count as above.
const fn leaves_to_explorer(theirs: Option<u32>, ours: Option<u32>) -> bool {
    match (theirs, ours) {
        (Some(theirs), Some(ours)) => theirs > ours,
        _ => true,
    }
}

/// The mandatory integrity level (the RID: 0x2000 medium, 0x3000 high) of `process`'s token.
fn integrity_level(process: windows::Win32::Foundation::HANDLE) -> Option<u32> {
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, TOKEN_MANDATORY_LABEL, TokenIntegrityLevel,
    };
    let mut token = windows::Win32::Foundation::HANDLE::default();
    // SAFETY: process is a valid handle; token is a valid out pointer.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) }.ok()?;
    // SAFETY: OpenProcessToken just opened this token for us; Owned closes it once, on every
    // path out of here.
    let token = unsafe { Owned::new(token) };
    // TOKEN_MANDATORY_LABEL followed by its SID; 64 bytes is plenty, u64 keeps it aligned.
    let mut buf = [0u64; 8];
    let mut len = 0u32;
    // SAFETY: buf and len are valid for the call; token is valid.
    let ok = unsafe {
        GetTokenInformation(
            *token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(&buf) as u32,
            &raw mut len,
        )
    };
    ok.ok()?;
    // SAFETY: the call filled buf with a TOKEN_MANDATORY_LABEL, which starts it (u64s keep it
    // aligned).
    let label = unsafe { &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let sid = label.Label.Sid;
    // SAFETY: the label's SID lies within buf and is valid.
    let count = unsafe { GetSidSubAuthorityCount(sid) };
    // SAFETY: GetSidSubAuthorityCount points into that SID.
    let count = unsafe { *count };
    (count > 0).then(|| {
        // SAFETY: the SID has `count` sub-authorities; the last one is the level.
        let level = unsafe { GetSidSubAuthority(sid, u32::from(count) - 1) };
        // SAFETY: GetSidSubAuthority points into that SID.
        unsafe { *level }
    })
}

/// Whether Shift is held down now, whichever window has the keyboard. Any thread.
pub fn shift_down() -> bool {
    // SAFETY: plain Win32 call; reads the key state, installs nothing.
    unsafe { GetAsyncKeyState(i32::from(VK_SHIFT.0)) < 0 }
}

/// The folder an Explorer window shows: its desktop-absolute parsing name and attributes.
fn read_location(browser: &IWebBrowser2) -> Option<(String, ShellAttrs, IFolderView2)> {
    let provider: IServiceProvider = browser.cast().ok()?;
    // SAFETY: a valid interface pointer; the result is an owned COM object.
    let shell_browser: IShellBrowser =
        unsafe { provider.QueryService(&SID_STopLevelBrowser) }.ok()?;
    // SAFETY: as above.
    let view = unsafe { shell_browser.QueryActiveShellView() }.ok()?;
    let folder_view: IFolderView2 = view.cast().ok()?;
    // SAFETY: as above.
    let folder: IPersistFolder2 = unsafe { folder_view.GetFolder() }.ok()?;
    // SAFETY: as above; the id list is ours and freed below.
    let pidl = unsafe { folder.GetCurFolder() }.ok()?;
    // SAFETY: pidl is a valid id list, not freed yet.
    let item: Result<IShellItem, _> = unsafe { SHCreateItemFromIDList(pidl) };
    // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };
    let item = item.ok()?;
    // SAFETY: a valid interface pointer; the string is ours and freed below.
    let name = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }.ok()?;
    // SAFETY: name is the NUL-terminated string just returned, not freed yet.
    let parsing = unsafe { name.to_string() }.ok();
    // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
    unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
    // SAFETY: a valid interface pointer.
    let flags = unsafe { item.GetAttributes(SFGAO_FILESYSTEM | SFGAO_STREAM) }.unwrap_or_default();
    let attrs = ShellAttrs {
        filesystem: flags.0 & SFGAO_FILESYSTEM.0 != 0,
        stream: flags.0 & SFGAO_STREAM.0 != 0,
    };
    Some((parsing?, attrs, folder_view))
}

/// The folder a window is navigating to, from its URL (known before the view exists). Only
/// `file:` URLs count.
fn navigation_path(browser: &IWebBrowser2) -> Option<String> {
    // SAFETY: a valid interface pointer; the URL is an owned BSTR.
    let url = unsafe { browser.LocationURL() }.ok()?;
    if url.len() < 5 || !url.to_string().get(..5)?.eq_ignore_ascii_case("file:") {
        return None;
    }
    let mut out = windows::core::PWSTR::null();
    // SAFETY: url is NUL-terminated and outlives the call; out is a valid out pointer, and the
    // string it gets is freed below.
    unsafe { PathCreateFromUrlAlloc(PCWSTR(url.as_ptr()), &raw mut out, 0) }.ok()?;
    // SAFETY: out is the NUL-terminated string just returned, not freed yet.
    let path = unsafe { out.to_string() }.ok();
    // SAFETY: allocated with the COM task allocator; freed once, here.
    unsafe { CoTaskMemFree(Some(out.0 as *const _)) };
    path
}

/// Full paths of the selected items.
fn read_selection(browser: &IWebBrowser2) -> Vec<String> {
    let Some((_, _, view)) = read_location(browser) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // SAFETY: a valid interface pointer; the result is an owned COM object.
    let Ok(array) = (unsafe { view.GetSelection(false) }) else {
        return out;
    };
    // SAFETY: as above.
    let count = unsafe { array.GetCount() }.unwrap_or(0);
    for ix in 0..count {
        // SAFETY: as above.
        let Ok(item) = (unsafe { array.GetItemAt(ix) }) else {
            continue;
        };
        // SAFETY: as above; the name is ours and freed below.
        if let Ok(name) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) } {
            // SAFETY: name is the NUL-terminated string just returned, not freed yet.
            if let Ok(path) = unsafe { name.to_string() } {
                out.push(path);
            }
            // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
            unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
        }
    }
    out
}

impl Watch {
    /// Notes every Explorer window that already exists, so only later ones are taken over.
    fn seed(&mut self) {
        let listed = self.list();
        self.tabs = listed.len();
        for (hwnd, _) in listed {
            self.seen.insert(hwnd);
        }
    }

    /// Explorer windows in the shell's list (one entry per tab).
    fn list(&self) -> Vec<(isize, IWebBrowser2)> {
        explorer_windows(&self.windows)
    }

    /// After `WindowRegistered`: scans until the new window is in the list, or the time is up.
    fn look(&mut self) {
        let Some(until) = self.looking_until else {
            return;
        };
        let found = self.scan().unwrap_or(false);
        if found || Instant::now() >= until {
            self.looking_until = None;
        }
    }

    /// Picks up windows with a handle not seen before; true when there was one. Errors mean the
    /// shell's list is gone.
    fn scan(&mut self) -> windows::core::Result<bool> {
        let shift = shift_down();
        // SAFETY: valid interface pointer.
        unsafe { self.windows.Count() }?;
        // Forget closed windows so a reused handle counts as new again.
        // SAFETY: IsWindow only inspects the handle.
        self.seen
            .retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool());
        let now = Instant::now();
        let mut found = false;
        let listed = self.list();
        let tabs = listed.len();
        for (hwnd, browser) in listed {
            if self.seen.insert(hwnd) {
                found = true;
                log::info!(
                    "takeover: new Explorer window {hwnd:x} (CabinetWClass of explorer.exe {}{})",
                    window_pid(HWND(hwnd as *mut _)),
                    if is_pre_hidden(hwnd) {
                        ", hidden as it showed"
                    } else {
                        ""
                    }
                );
                self.candidates.push(Candidate {
                    hwnd,
                    browser,
                    first_seen: now,
                    shift,
                    stage: Stage::Looking,
                });
            }
        }
        if !found && tabs > self.tabs {
            log::info!(
                "takeover: {} new tab(s) in Explorer windows already open, left alone",
                tabs - self.tabs
            );
        }
        self.tabs = tabs;
        self.step();
        Ok(found)
    }

    /// Moves every candidate along; runs on the fast timer and right after a scan.
    fn step(&mut self) {
        let mut candidates = std::mem::take(&mut self.candidates);
        candidates.retain_mut(|c| {
            let done = self.advance(c);
            if done {
                // Finished while still looking: left to File Explorer, so a window hidden as it
                // showed is shown again. The other stages show or close it themselves.
                finish_pre_hidden(c.hwnd, matches!(c.stage, Stage::Looking));
            }
            !done
        });
        // advance() never adds candidates; scan() is the only producer.
        self.candidates = candidates;
        show_unclaimed_pre_hidden(
            |hwnd| self.candidates.iter().any(|c| c.hwnd == hwnd),
            Instant::now(),
        );
    }

    /// Returns `true` when the candidate is finished.
    #[expect(clippy::too_many_lines, reason = "one candidate's steps, in order")]
    fn advance(&self, c: &mut Candidate) -> bool {
        let hwnd = HWND(c.hwnd as *mut _);
        // SAFETY: IsWindow only inspects the handle.
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            // Only noted: a window that goes while hidden (File Explorer moved its folder into a
            // window already open, say) is what tells such a case apart in a log (#1336).
            if !matches!(c.stage, Stage::Looking) {
                log::info!("takeover: window {:x} went away while hidden", c.hwnd);
            }
            return true;
        }
        let now = Instant::now();
        match &c.stage {
            Stage::Looking => {
                // The window's view comes up late; the navigation URL is known earlier, which
                // lets the window disappear sooner. The real folder is checked afterwards.
                let located = read_location(&c.browser)
                    .map(|(parsing, attrs, _)| (parsing, attrs, Some(now)))
                    .or_else(|| {
                        // Through an archive the URL can't tell a folder from a file: that waits
                        // for the view.
                        let path = navigation_path(&c.browser)
                            .filter(|path| !takeover::may_be_in_archive(path))?;
                        let attrs = ShellAttrs {
                            filesystem: true,
                            stream: false,
                        };
                        Some((path, attrs, None))
                    });
                let Some((parsing, attrs, view_ready)) = located else {
                    let gave_up = now.duration_since(c.first_seen) > VIEW_TIMEOUT;
                    if gave_up {
                        log::info!("takeover: window {:x} never showed a folder", c.hwnd);
                    }
                    return gave_up;
                };
                let Some(target) = self.decide(c, hwnd, &parsing, attrs) else {
                    return true;
                };
                // Hide right away so the window doesn't linger while Arke opens. Ignored: a
                // window that doesn't hide only stays on screen until it is closed.
                // SAFETY: asynchronous post to a window handle.
                let _ = unsafe { ShowWindowAsync(hwnd, SW_HIDE) };
                // Names the window and its process, and how it got past the early path: what a
                // report needs to tell why File Explorer showed before Arke (#2253).
                log::info!(
                    "takeover: hiding window {:x} (CabinetWClass of explorer.exe {}) showing \
                     {parsing}, {} ms after it was found; {}",
                    c.hwnd,
                    window_pid(hwnd),
                    now.duration_since(c.first_seen).as_millis(),
                    if is_pre_hidden(c.hwnd) {
                        "hidden as it showed already".to_owned()
                    } else {
                        early_left_note()
                    }
                );
                c.stage = Stage::Selecting {
                    target,
                    view_ready,
                    hidden_after: now.duration_since(c.first_seen),
                };
                false
            }
            Stage::Selecting {
                target,
                view_ready,
                hidden_after,
            } => {
                let Some(ready) = *view_ready else {
                    // Decided from the URL: confirm with the real folder before going on.
                    match read_location(&c.browser) {
                        Some((parsing, attrs, _)) => {
                            if takeover::classify(&parsing, attrs).as_ref() == Some(target) {
                                c.stage = Stage::Selecting {
                                    target: target.clone(),
                                    view_ready: Some(now),
                                    hidden_after: *hidden_after,
                                };
                                return false;
                            }
                            log::info!(
                                "takeover: {parsing} is not what the URL said, showing window \
                                 {:x} again",
                                c.hwnd
                            );
                        }
                        None if now.duration_since(c.first_seen) <= VIEW_TIMEOUT => return false,
                        None => {}
                    }
                    // Ignored, as for every show below: there is nothing else to try.
                    // SAFETY: asynchronous post to a window handle.
                    let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNA) };
                    return true;
                };
                let folder_target = matches!(target, Target::Folder(_));
                let items = if folder_target {
                    read_selection(&c.browser)
                } else {
                    Vec::new()
                };
                if folder_target && items.is_empty() && now.duration_since(ready) < SELECTION_WAIT {
                    return false;
                }
                let select: Vec<String> = match target {
                    Target::Folder(folder) => takeover::selected_names(folder, &items),
                    _ => Vec::new(),
                };
                let selected = select.len();
                let (reply, answer) = flume::bounded(1);
                let kept = Arc::new(AtomicBool::new(false));
                // SAFETY: only reads the window's thread id.
                let explorer_thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
                let request = OpenRequest {
                    target: target.clone(),
                    select,
                    explorer_thread,
                    early: false,
                    // File Explorer may show a drive that Arke can't see.
                    unchecked: matches!(
                        target,
                        Target::Folder(folder) if drive_not_seen(folder, drive_type)
                    ),
                    reply,
                    explorer_kept: Arc::clone(&kept),
                };
                if self.tx.send(request).is_err() {
                    // Arke is shutting down.
                    // SAFETY: asynchronous post to a window handle.
                    let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNA) };
                    return true;
                }
                c.stage = Stage::Opening {
                    reply: answer,
                    kept,
                    since: now,
                    shown: *hidden_after,
                    selected,
                };
                false
            }
            Stage::Opening {
                reply,
                kept,
                since,
                shown,
                selected,
            } => match reply.try_recv() {
                Ok(true) => {
                    // SAFETY: valid interface pointer; closes the Explorer window.
                    let closed = unsafe { c.browser.Quit() };
                    log::info!(
                        "takeover: Explorer window {:x} visible {} ms before hiding, Arke opened in \
                         {} ms, {} ms from the window appearing to closing it, {} selected ({})",
                        c.hwnd,
                        shown.as_millis(),
                        now.duration_since(*since).as_millis(),
                        now.duration_since(c.first_seen).as_millis(),
                        selected,
                        closed.map_or_else(|e| format!("Quit failed: {e}"), |()| "closed".into())
                    );
                    true
                }
                Ok(false) | Err(flume::TryRecvError::Disconnected) => {
                    log::warn!(
                        "takeover: Arke could not open the folder, showing Explorer's window {:x} \
                         again",
                        c.hwnd
                    );
                    // SAFETY: asynchronous post to a window handle.
                    let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNA) };
                    true
                }
                Err(flume::TryRecvError::Empty) => {
                    if now.duration_since(*since) > OPEN_TIMEOUT {
                        // Before the window shows: Arke, answering late, then leaves the folder to
                        // it instead of showing it as well (#1336).
                        kept.store(true, Ordering::SeqCst);
                        log::warn!(
                            "takeover: no answer from Arke within {} ms, showing Explorer's \
                             window {:x} again",
                            OPEN_TIMEOUT.as_millis(),
                            c.hwnd
                        );
                        // SAFETY: asynchronous post to a window handle.
                        let _ = unsafe { ShowWindowAsync(hwnd, SW_SHOWNA) };
                        return true;
                    }
                    false
                }
            },
        }
    }

    /// What to do with a window showing `parsing`; `None` leaves it to Explorer.
    fn decide(
        &self,
        c: &Candidate,
        hwnd: HWND,
        parsing: &str,
        attrs: ShellAttrs,
    ) -> Option<Target> {
        let Some(target) = takeover::classify(parsing, attrs) else {
            log::info!("takeover: leaving {parsing} to Explorer");
            return None;
        };
        if !takeover::watcher_takes(&target) {
            log::info!("takeover: File Explorer opened at {parsing}, leaving it");
            // Where Windows sends Win+E straight to File Explorer, this is what a Win+E looks like
            // when Windows removed the Win+E hook: the hook (if one runs) installs itself again,
            // so the next Win+E opens Arke (#34). With no hook running, it logs why none runs.
            super::e_hook::refresh(|| describe_used_before(hwnd));
            return None;
        }
        if !takeover::allowed_by_test_root(&target, self.test_root.as_deref()) {
            return None;
        }
        if c.shift || shift_down() {
            log::info!("takeover: Shift held, leaving {parsing} to Explorer");
            return None;
        }
        if above_us(hwnd) {
            log::info!(
                "takeover: window above Arke's integrity level, leaving {parsing} to Explorer"
            );
            return None;
        }
        if let Target::Folder(folder) = &target
            && BYPASS.lock().take(folder, Instant::now())
        {
            log::info!("takeover: Arke asked for this window, leaving {parsing} to Explorer");
            return None;
        }
        if let Target::Folder(folder) = &target
            && handed_to_explorer(folder)
        {
            log::info!("takeover: {parsing} is on a drive handed to Explorer, leaving it");
            return None;
        }
        Some(target)
    }

    /// The fast timer runs only while a window is being examined or looked for.
    fn update_timer(&mut self) {
        let busy = !self.candidates.is_empty() || self.looking_until.is_some() || early_busy();
        if busy && self.fast_timer == 0 {
            // SAFETY: a thread timer; WM_TIMER arrives in this thread's queue.
            self.fast_timer = unsafe { SetTimer(None, 0, FAST_TICK_MS, None) };
        } else if !busy && self.fast_timer != 0 {
            // Ignored: a timer that is already gone needs no killing; it is forgotten either way.
            // SAFETY: kills the timer created above.
            let _ = unsafe { KillTimer(None, self.fast_timer) };
            self.fast_timer = 0;
        }
    }
}

/// `GetExitCodeProcess` for a process still running.
const STILL_ACTIVE: u32 = 259;
/// Thread message to the takeover thread: a judged process ended (`wParam`: its entry's serial).
const WM_PROCESS_EXITED: u32 = WM_APP + 0x285;
/// Command lines longer than this (bytes) are left to the watcher.
const COMMAND_LINE_MAX: u32 = 0x1_0000;
/// `GetDriveTypeW` answers for drives that answer at once.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;
/// `GetDriveTypeW` for a mapped network drive: taken without looking.
const DRIVE_REMOTE: u32 = 4;

thread_local! {
    /// The early path's state. It lives on the takeover thread, where the hook calls in.
    static EARLY: RefCell<Option<Early>> = const { RefCell::new(None) };
    /// Processes whose first window came while `EARLY` was in use: noted as left alone at the next
    /// chance, so none is judged at a later window instead of its first.
    static MISSED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

/// The early path: File Explorer's launcher ended before it opens a window (#285).
struct Early {
    tx: flume::Sender<OpenRequest>,
    test_root: Option<PathBuf>,
    /// `%SystemRoot%\` in lowercase; File Explorer is `explorer.exe` there (or in `SysWOW64`).
    windows_dir: Vec<u16>,
    /// Arke's integrity level.
    ours: Option<u32>,
    /// When the hook was set (FILETIME ticks): File Explorer processes started before are never
    /// ended.
    hooked: u64,
    /// Every running process judged so far, each with its handle and a wait that removes it when
    /// it ends ([`forget_exited`]).
    judged: takeover::Judged<Kept>,
    /// The takeover thread, where the exit waits post to.
    thread: u32,
    /// Serial of the next entry in `judged`, so an exit report finds its own entry only.
    next_serial: u32,
    /// What Arke could not open and gave back to File Explorer: that launcher is Arke's own and is
    /// left alone even when its parent can't be read, or ending it would only loop.
    given_back: takeover::GivenBack,
    /// Requests waiting for Arke's answer.
    pending: Vec<Pending>,
    /// A launcher Arke would have taken but could not end asked File Explorer for this: the next
    /// File Explorer window that shows is hidden as it shows ([`on_folder_window_shown`], #2253).
    expected: Option<Expected>,
    /// The hook that sees that window show; set only while a window is expected.
    expect_hook: Option<WinEventHook>,
    /// The last File Explorer launcher left alone, for the log line of the window the watcher
    /// takes next (#2253).
    left: Option<Left>,
}

/// The folder of a launcher the early path could not end, until its window shows.
struct Expected {
    target: Target,
    since: Instant,
    /// File Explorer windows created since: only one of these is hidden as it shows, never a
    /// window that was there before (one the watcher shows again, say).
    created: Vec<isize>,
}

/// A File Explorer launcher the early path left alone, and why.
struct Left {
    pid: u32,
    args: String,
    why: &'static str,
    at: Instant,
}

struct Pending {
    target: Target,
    select: Vec<String>,
    reply: flume::Receiver<bool>,
    since: Instant,
    /// A network folder nobody looked at ([`OpenRequest::unchecked`]): no answer in time gives it
    /// back to File Explorer instead of leaving it to Arke.
    unchecked: bool,
}

/// Unhooks and drops the state when the takeover thread ends: every exit wait is unregistered
/// (waiting for a running callback) before its handle closes. Reports still in the queue then find
/// nothing.
struct EarlyHook(HWINEVENTHOOK);

impl Drop for EarlyHook {
    fn drop(&mut self) {
        // Ignored: nothing else can be done here, and the hook goes with Arke's process at the
        // latest.
        // SAFETY: the hook was set on this thread by `start_early`.
        let _ = unsafe { UnhookWinEvent(self.0) };
        EARLY.with(|early| early.borrow_mut().take());
    }
}

/// A process handle, closed on drop.
struct Process(Owned<HANDLE>);

/// What is kept for a judged process. Fields drop in order: the wait is unregistered before the
/// handle it waits on closes.
struct Kept {
    /// Reported by `wait` when the process ends.
    serial: u32,
    /// `None` when it couldn't be registered (no `SYNCHRONIZE` access): the entry then goes when
    /// [`takeover::Judged`] reaches its bound.
    _wait: Option<ExitWait>,
    /// Keeps the id from going to another process while noted. `None`: it couldn't be opened, so
    /// it can't be ended either; dropped when the list reaches its bound.
    process: Option<Process>,
}

/// A thread pool wait on a process handle that posts [`WM_PROCESS_EXITED`] once it ends.
struct ExitWait(HANDLE);

impl Drop for ExitWait {
    fn drop(&mut self) {
        // Ignored: a failure leaves nothing to clean up here, and a late callback only posts a
        // report that finds no entry.
        // SAFETY: the wait came from RegisterWaitForSingleObject and is unregistered once.
        // INVALID_HANDLE_VALUE waits for a callback that is running to return (it only posts a
        // message), so the handle can be closed after this. Never called from that callback.
        let _ = unsafe { UnregisterWaitEx(self.0, Some(INVALID_HANDLE_VALUE)) };
    }
}

/// Opens a process to keep while it is noted: with `SYNCHRONIZE` so its end can be waited for,
/// else query-only.
fn open_kept(pid: u32) -> Option<Process> {
    // SAFETY: OpenProcess only returns a handle, closed when its `Process` drops.
    unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    }
    // SAFETY: as above.
    .or_else(|_| unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    .ok()
    // SAFETY: OpenProcess just opened this handle for us; Owned closes it once.
    .map(|handle| Process(unsafe { Owned::new(handle) }))
}

/// Registers a wait on `handle` that posts [`WM_PROCESS_EXITED`] with `serial` to `thread` once,
/// when it is signaled (a process: when it ends). `None` for one that can't be waited for.
fn watch_exit(handle: &Process, thread: u32, serial: u32) -> Option<ExitWait> {
    // The thread and the serial travel as the context value; nothing is allocated or shared.
    let context = usize::try_from((u64::from(thread) << 32) | u64::from(serial)).ok()?;
    // Tried first: the thread pool doesn't refuse a handle that can't be waited for, it raises
    // 0xC000070A, which ended Arke (#1410). Asking for `SYNCHRONIZE` doesn't settle it either:
    // security software may take it out of a handle that opened fine.
    // SAFETY: an open handle and no waiting; a process that can't be waited for gives WAIT_FAILED.
    if unsafe { WaitForSingleObject(*handle.0, 0) } == WAIT_FAILED {
        return None;
    }
    let mut wait = HANDLE::default();
    // SAFETY: `wait` is a valid out pointer; `handle` stays open until the wait is unregistered
    // (`Kept` drops the wait first). The callback only reads the context value and posts.
    unsafe {
        RegisterWaitForSingleObject(
            &raw mut wait,
            *handle.0,
            Some(on_process_exited),
            Some(std::ptr::without_provenance(context)),
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    }
    .ok()?;
    Some(ExitWait(wait))
}

/// Runs on a thread pool thread when a judged process ends: only tells the takeover thread, which
/// owns the list ([`forget_exited`]).
///
/// # Safety
///
/// Called by Windows for a wait set by [`watch_exit`], with its context value.
unsafe extern "system" fn on_process_exited(context: *mut std::ffi::c_void, _: bool) {
    let value = context.addr() as u64;
    let (thread, serial) = ((value >> 32) as u32, value as u32);
    // Ignored: it fails only once the takeover thread is gone, and with it the list the report
    // was for.
    // SAFETY: posts a message to the takeover thread's queue; fails harmlessly once it is gone.
    let _ = unsafe {
        PostThreadMessageW(
            thread,
            WM_PROCESS_EXITED,
            WPARAM(serial as usize),
            LPARAM(0),
        )
    };
}

/// [`WM_PROCESS_EXITED`] on the takeover thread: the process with that serial ended, so its entry
/// goes now (the wait is unregistered and the handle closed, releasing its id) rather than when
/// the list fills.
fn forget_exited(serial: u32) {
    let gone = EARLY.with(|early| {
        let mut early = early.try_borrow_mut().ok()?;
        early
            .as_mut()?
            .judged
            .forget(|_, kept| kept.serial == serial)
    });
    // Dropped outside the borrow: unregistering waits for the callback to return.
    drop(gone);
}

/// Starts the early path on the takeover thread, unless `ARKE_EARLY_TAKEOVER=0` (for comparing
/// with the watcher alone).
fn start_early(tx: &flume::Sender<OpenRequest>, test_root: Option<PathBuf>) -> Option<EarlyHook> {
    if std::env::var_os("ARKE_EARLY_TAKEOVER").is_some_and(|v| v.to_str() == Some("0")) {
        log::info!("takeover: early path off (ARKE_EARLY_TAKEOVER=0)");
        return None;
    }
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut windows_dir: Vec<u16> = root.encode_wide().map(lower).collect();
    while windows_dir.last() == Some(&u16::from(b'\\')) {
        windows_dir.pop();
    }
    windows_dir.push(u16::from(b'\\'));
    // SAFETY: the pseudo handle of this process needs no closing.
    let ours = integrity_level(unsafe { GetCurrentProcess() });
    // Read before the hook is set: a process started before this is older than the hook. The
    // precise clock, so one started in the same scheduler tick doesn't count as newer.
    // SAFETY: plain Win32 call.
    let hooked = ticks(unsafe { GetSystemTimePreciseAsFileTime() });
    EARLY.with(|early| {
        *early.borrow_mut() = Some(Early {
            tx: tx.clone(),
            test_root,
            windows_dir,
            ours,
            hooked,
            judged: takeover::Judged::default(),
            // SAFETY: plain Win32 call; this is the takeover thread.
            thread: unsafe { GetCurrentThreadId() },
            next_serial: 0,
            given_back: takeover::GivenBack::default(),
            pending: Vec::new(),
            expected: None,
            expect_hook: None,
            left: None,
        });
    });
    // SAFETY: an out-of-context hook: Windows posts the events to this thread, which has a message
    // loop, and calls `on_window_created` from it; nothing is loaded into other processes. Arke's
    // own windows are skipped.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_CREATE,
            EVENT_OBJECT_CREATE,
            None,
            Some(on_window_created),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if hook.is_invalid() {
        log::info!("takeover: cannot watch new windows, early path off");
        EARLY.with(|early| early.borrow_mut().take());
        return None;
    }
    log::info!("takeover: early path on");
    Some(EarlyHook(hook))
}

/// Every window created on the desktop. Cheap for processes already looked at: one id lookup, no
/// allocation or I/O.
///
/// # Safety
///
/// Called by Windows (the hook set in `start_early`) on the takeover thread.
unsafe extern "system" fn on_window_created(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    // Windows themselves (CHILDID_SELF is 0), not their parts.
    if hwnd.0.is_null() || object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let mut pid = 0u32;
    // SAFETY: valid out pointer; a window already gone gives 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    if pid == 0 {
        return;
    }
    let opened = EARLY.with(|early| {
        let Ok(mut early) = early.try_borrow_mut() else {
            // Busy: called again while the state is in use. Nothing that holds it pumps messages,
            // so this shouldn't happen; if it does, the process is left alone (the watcher still
            // sees its window) rather than judged at a later window.
            MISSED.with(|missed| {
                if let Ok(mut missed) = missed.try_borrow_mut() {
                    missed.push(pid);
                }
            });
            return false;
        };
        let Some(early) = early.as_mut() else {
            return false;
        };
        // Only while a launcher's window is expected, so the class is read for no other window.
        if early.expected.is_some() && class_name(hwnd) == EXPLORER_CLASS {
            early.note_created(hwnd.0 as isize);
        }
        !early.judged.contains(pid) && early.examine(hwnd, pid)
    });
    if opened {
        // So the fast timer waits for Arke's answer.
        wake_loop();
    }
}

impl Early {
    /// The first window of a process not judged yet: judges it, once, and notes it with its handle
    /// whatever the answer. True when its folder went to Arke.
    fn examine(&mut self, hwnd: HWND, pid: u32) -> bool {
        self.note_missed();
        if self.judged.contains(pid) {
            return false;
        }
        // Kept while the process is noted: that keeps its id from going to another process, so
        // the id alone finds it later.
        let Some(process) = open_kept(pid) else {
            // Can't be looked at, so can't be ended either.
            self.note(pid, None, None);
            return false;
        };
        let (taken, created) = self.judge(hwnd, pid, &process);
        self.note(pid, created, Some(process));
        taken
    }

    /// Notes a judged process, with a wait that removes it the moment it ends. When the list is
    /// full (ends nobody heard of), those that ended are dropped first.
    fn note(&mut self, pid: u32, created: Option<u64>, process: Option<Process>) {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);
        let wait = process
            .as_ref()
            .and_then(|p| watch_exit(p, self.thread, serial));
        let kept = Kept {
            serial,
            _wait: wait,
            process,
        };
        let key = takeover::ProcessKey { pid, created };
        self.judged.note(key, kept, |_, kept| {
            kept.process.as_ref().is_none_or(exited)
        });
    }

    /// Notes the processes whose first window came while the state was in use, as left alone.
    fn note_missed(&mut self) {
        let missed = MISSED.with(|missed| {
            missed
                .try_borrow_mut()
                .map_or_else(|_| Vec::new(), |mut missed| std::mem::take(&mut *missed))
        });
        for pid in missed {
            if !self.judged.contains(pid) {
                let process = open_kept(pid);
                self.note(pid, None, process);
            }
        }
    }

    /// Notes a launcher left alone, for the log line of the window the watcher takes next
    /// ([`early_left_note`]).
    fn leave(&mut self, pid: u32, args: String, why: &'static str) {
        self.left = Some(Left {
            pid,
            args,
            why,
            at: Instant::now(),
        });
    }

    /// A launcher Arke could not end asked File Explorer for `target`: its window is hidden as it
    /// shows ([`on_folder_window_shown`]). The hook for that is set now, and removed once no window
    /// is expected ([`Self::poll`]).
    fn expect(&mut self, target: Target, now: Instant) {
        if self.expect_hook.is_none() {
            self.expect_hook = hook_shows(0, on_folder_window_shown);
        }
        if self.expect_hook.is_none() {
            log::info!(
                "takeover: early: cannot watch windows show; File Explorer's window for \
                 {target:?} shows until the watcher takes it"
            );
            return;
        }
        log::info!(
            "takeover: early: hiding File Explorer's window for {target:?} as soon as it shows"
        );
        self.note_expected(target, now);
        // So the fast timer runs, and removes the hook once no window is expected.
        wake_loop();
    }

    fn note_expected(&mut self, target: Target, now: Instant) {
        self.expected = Some(Expected {
            target,
            since: now,
            created: Vec::new(),
        });
    }

    /// A File Explorer window `hwnd` was created: while one is expected, it may be the one.
    fn note_created(&mut self, hwnd: isize) {
        if let Some(expected) = &mut self.expected {
            expected.created.push(hwnd);
        }
    }

    /// The folder of the window expected at `now`, once, if `hwnd` may be that window (created
    /// since it was expected); `None` when it can't be, or it was asked for too long ago.
    fn take_expected(&mut self, hwnd: isize, now: Instant) -> Option<Target> {
        let expected = self.expected.as_ref()?;
        if !still_expected(expected, now) || !expected.created.contains(&hwnd) {
            return None;
        }
        self.expected.take().map(|expected| expected.target)
    }

    /// Whether to end the process that made window `hwnd`, and does so. Also gives when a File
    /// Explorer process started (read for those only).
    fn judge(&mut self, hwnd: HWND, pid: u32, process: &Process) -> (bool, Option<u64>) {
        // The process may have ended between the event and `OpenProcess`, and its id gone to a new
        // one. A window ends with its process, so if the window still names `pid`, the handle is
        // its process; otherwise it is left alone.
        let mut owner = 0u32;
        // SAFETY: valid out pointer; a window already gone gives 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut owner)) };
        if owner != pid || !self.is_file_explorer(process) {
            return (false, None);
        }
        let Some(created) = process_created(process) else {
            return (false, None);
        };
        if !takeover::started_after(created, self.hooked) {
            log::debug!("takeover: early: explorer.exe {pid} predates the hook, leaving it");
            if shell_pid() != Some(pid) {
                self.leave(pid, String::new(), "it was running before Arke watched");
            }
            return (false, Some(created));
        }
        let Some((launched, select)) = self.wanted(pid, process) else {
            return (false, Some(created));
        };
        (self.take(pid, created, launched, select), Some(created))
    }

    fn is_file_explorer(&self, process: &Process) -> bool {
        let mut buf = [0u16; 512];
        let mut len = u32::try_from(buf.len()).unwrap_or(0);
        // SAFETY: `buf` is writable for `len` characters; the handle has query access.
        let named = unsafe {
            QueryFullProcessImageNameW(
                *process.0,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &raw mut len,
            )
        };
        named.is_ok() && is_explorer_image(&buf[..len as usize], &self.windows_dir)
    }

    /// What File Explorer's launcher would open, when the watcher would take that window; `None`
    /// leaves it alone. Only cheap checks come before the command line is read, nothing touches
    /// the disk before the arguments are understood, and network folders aren't touched at all.
    fn wanted(&mut self, pid: u32, process: &Process) -> Option<(takeover::Launched, Vec<String>)> {
        // The shell itself; with no shell running, File Explorer may be starting as the shell.
        if shell_pid()? == pid {
            return None;
        }
        let ours = parent_pid(process) == Some(std::process::id());
        let Some(line) = command_line(process) else {
            self.leave(pid, String::new(), "its command line can't be read");
            return None;
        };
        let args = takeover::command_line_arguments(&line);
        let Some(launch) = takeover::parse_explorer_args(args) else {
            log::debug!("takeover: early: leaving explorer.exe {args}");
            self.leave(
                pid,
                args.to_owned(),
                "arguments the early path doesn't read",
            );
            return None;
        };
        if shift_down() {
            log::info!("takeover: early: Shift held, leaving explorer.exe {args}");
            return None;
        }
        let launched = takeover::launch_target(&launch, on_disk);
        let takes = launched.as_ref().is_some_and(|launched| {
            takeover::watcher_takes(&launched.target)
                && takeover::allowed_by_test_root(&launched.target, self.test_root.as_deref())
        });
        // Checked once what the launcher opens is known, in the order the watcher decides a
        // window: Arke leaves Home and This PC to File Explorer at any level, so the line says
        // whether this launcher was one Arke would have taken, and what started it.
        let level = integrity_level(*process.0);
        if leaves_to_explorer(level, self.ours) {
            let parent = parent_pid(process).and_then(|parent| {
                let name = super::inuse::exe_name(parent)?;
                Some((name, shell_pid() == Some(parent)))
            });
            log::info!(
                "takeover: early: {}",
                launcher_above_text(
                    (level, self.ours),
                    parent.as_ref().map(|(name, shell)| (name.as_str(), *shell)),
                    takes,
                )
            );
            self.leave(pid, args.to_owned(), "above Arke's integrity level");
            // Arke can't end it, so its folder reaches the shell, whose window the watcher takes
            // as usual: hide that window as it shows instead of after it was on screen (#2253).
            // Not when the watcher would leave it (Arke asked for it), which would only delay it.
            if takes
                && let Some(launched) = launched
                && !bypassed(&launched.target)
            {
                self.expect(launched.target, Instant::now());
            }
            return None;
        }
        let Some(launched) = launched else {
            log::debug!("takeover: early: leaving explorer.exe {args} (not a folder Arke takes)");
            self.leave(
                pid,
                args.to_owned(),
                "not a folder Arke takes, as far as it looked",
            );
            return None;
        };
        if !takes {
            return None;
        }
        let target = &launched.target;
        // Before the parent check, so Arke's own launcher uses the mark up.
        if self.given_back.take(target) {
            log::info!("takeover: early: Arke gave {target:?} back to File Explorer, leaving it");
            return None;
        }
        // "Show in File Explorer": Arke started it.
        if ours {
            return None;
        }
        // Arke's own request that didn't come from Arke's process; the watcher uses up the mark.
        if bypassed(target) {
            return None;
        }
        Some((launched, launch.select.into_iter().collect()))
    }

    /// Ends the launcher and opens its folder in Arke, as soon as it is seen. Ending fails once the
    /// launcher is gone: then nothing more happens and the watcher sees the window. If it had
    /// handed the folder to the shell already, the window comes anyway and the watcher takes it as
    /// usual; Arke shows it in the tab opened here, if that tab still shows it (`lib.rs`
    /// `open_taken_over`). The caller holds a handle to the launcher, so `pid` is still its id.
    fn take(
        &mut self,
        pid: u32,
        created: u64,
        launched: takeover::Launched,
        select: Vec<String>,
    ) -> bool {
        let takeover::Launched { target, unchecked } = launched;
        // SAFETY: a terminate-only handle, closed when it drops.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
            log::info!(
                "takeover: early: cannot end File Explorer's launcher (explorer.exe {pid}) for \
                 {target:?}"
            );
            // Its window comes: hidden as it shows (#2253).
            self.expect(target, Instant::now());
            return false;
        };
        // SAFETY: OpenProcess just opened this handle for us; Owned closes it once.
        let killer = Process(unsafe { Owned::new(handle) });
        // SAFETY: ends `explorer.exe <folder>`, the launcher looked at above (the caller's handle
        // keeps its id from being reused); the shell and every other File Explorer process are left
        // alone. Exit code 1 is what File Explorer's launcher returns on its own, too.
        if let Err(err) = unsafe { TerminateProcess(*killer.0, 1) } {
            log::info!(
                "takeover: early: launcher explorer.exe {pid} gone ({err}), leaving it to the \
                 watcher"
            );
            // It handed its folder over before it went: its window comes, hidden as it shows.
            self.expect(target, Instant::now());
            return false;
        }
        // Only for the log (measuring how much room is left): nothing depends on it.
        // SAFETY: plain Win32 call.
        let now_ticks = ticks(unsafe { GetSystemTimePreciseAsFileTime() });
        log::info!(
            "takeover: early: ended File Explorer's launcher (explorer.exe {pid}) {} ms after it \
             started, opening {target:?} in Arke ({} selected{})",
            now_ticks.saturating_sub(created) / 10_000,
            select.len(),
            if unchecked {
                ", on the network: Arke checks it first"
            } else {
                ""
            }
        );
        let (reply, answer) = flume::bounded(1);
        let request = OpenRequest {
            target: target.clone(),
            select: select.clone(),
            // No Explorer window; Arke comes to the front through the foreground thread.
            explorer_thread: 0,
            early: true,
            unchecked,
            reply,
            // Never set: no window of File Explorer's waits for the answer.
            explorer_kept: Arc::default(),
        };
        // Arke shutting down drops the request; `poll` then sees no answer and gives the folder
        // back to File Explorer.
        let _ = self.tx.send(request);
        self.pending.push(Pending {
            target,
            select,
            reply: answer,
            since: Instant::now(),
            unchecked,
        });
        true
    }

    /// Takes Arke's answers; returns what Arke could not open. A request with no answer in time is
    /// dropped (Arke is only slow to open a local folder), unless it is an unchecked network
    /// folder: that goes back to File Explorer, and dropping its receiver tells Arke not to open
    /// it any more.
    fn poll(&mut self, now: Instant) -> Vec<(Target, Vec<String>)> {
        if let Some(expected) = &self.expected
            && !still_expected(expected, now)
        {
            log::info!(
                "takeover: early: no File Explorer window showed for {:?} in {} ms, no longer \
                 waiting for one",
                expected.target,
                VIEW_TIMEOUT.as_millis()
            );
            self.expected = None;
        }
        if self.expected.is_none() {
            // Unhooked once nothing is expected: no show event of any program reaches Arke then.
            self.expect_hook = None;
        }
        let mut failed = Vec::new();
        self.pending.retain(|p| match p.reply.try_recv() {
            Ok(true) => false,
            Ok(false) | Err(flume::TryRecvError::Disconnected) => {
                failed.push((p.target.clone(), p.select.clone()));
                false
            }
            Err(flume::TryRecvError::Empty) => {
                let waiting = now.duration_since(p.since) <= OPEN_TIMEOUT;
                if !waiting && p.unchecked {
                    log::info!(
                        "takeover: early: no answer from Arke in time for network folder {:?}, \
                         giving it back to File Explorer",
                        p.target
                    );
                    failed.push((p.target.clone(), p.select.clone()));
                } else if !waiting {
                    log::info!("takeover: early: no answer from Arke for {:?}", p.target);
                }
                waiting
            }
        });
        for (target, _) in &failed {
            // The launcher that reopens them must not be ended.
            self.given_back.add(target.clone());
        }
        failed
    }
}

/// Runs on the fast timer: a folder Arke could not open goes back to File Explorer, since its
/// launcher was ended.
fn poll_early() {
    let failed = EARLY.with(|early| {
        let Ok(mut early) = early.try_borrow_mut() else {
            return Vec::new();
        };
        early
            .as_mut()
            .map_or_else(Vec::new, |early| early.poll(Instant::now()))
    });
    for (target, select) in failed {
        reopen_in_explorer(&target, &select);
    }
}

/// Whether Arke's answer to an early request is awaited, a window is expected or one hidden as it
/// showed waits for the watcher (the fast timer keeps running).
fn early_busy() -> bool {
    let early = EARLY.with(|early| {
        early.try_borrow().is_ok_and(|early| {
            early.as_ref().is_some_and(|e| {
                !e.pending.is_empty() || e.expected.is_some() || e.expect_hook.is_some()
            })
        })
    });
    early || PRE_HIDDEN.with(|hidden| hidden.try_borrow().is_ok_and(|h| !h.is_empty()))
}

/// Whether a window expected since `expected.since` may still come at `now`: a launcher's window
/// that takes longer than the watcher waits for a view ([`VIEW_TIMEOUT`]) is not waited for either.
fn still_expected(expected: &Expected, now: Instant) -> bool {
    now.saturating_duration_since(expected.since) <= VIEW_TIMEOUT
}

/// A Target Arke itself asked File Explorer for, or one on a drive handed to it: the watcher leaves
/// its window alone, and so does the early path.
fn bypassed(target: &Target) -> bool {
    matches!(target, Target::Folder(folder)
        if BYPASS.lock().holds(folder, Instant::now()) || handed_to_explorer(folder))
}

/// A WinEvent hook, removed when dropped.
struct WinEventHook(HWINEVENTHOOK);

impl Drop for WinEventHook {
    fn drop(&mut self) {
        // Ignored: nothing else can be done here, and the hook goes with Arke's process at the
        // latest.
        // SAFETY: the hook was set on this thread by `hook_shows`.
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

/// The signature of a WinEvent callback.
type WinEventCallback = unsafe extern "system" fn(HWINEVENTHOOK, u32, HWND, i32, i32, u32, u32);

/// An out-of-context hook on windows being shown (`EVENT_OBJECT_SHOW`) in process `pid`, or in
/// every process but Arke's with 0. Windows posts the events to this thread, which must pump
/// messages, and calls `callback` from there; nothing is loaded into other processes.
fn hook_shows(pid: u32, callback: WinEventCallback) -> Option<WinEventHook> {
    // SAFETY: an out-of-context hook, as `start_early` sets; the takeover thread has a message
    // loop.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(callback),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    (!hook.is_invalid()).then(|| WinEventHook(hook))
}

/// Wakes the takeover thread's message loop: a WinEvent callback runs inside `GetMessageW`, which
/// then keeps waiting (see `sink`), and the fast timer starts only once the loop goes round.
fn wake_loop() {
    // SAFETY: plain Win32 call.
    let thread = unsafe { GetCurrentThreadId() };
    // Ignored: only a wake-up; the slow timer gets there too if it is lost.
    // SAFETY: posts an empty message to this thread's queue.
    let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
}

thread_local! {
    /// File Explorer windows hidden as they showed ([`on_folder_window_shown`]), with when: each is
    /// shown again unless the watcher takes it.
    static PRE_HIDDEN: RefCell<Vec<(isize, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// Every new window that shows while a launcher's window is expected ([`Early::expect`]): the first
/// File Explorer window is hidden at once and left to the watcher, which decides it like any other.
///
/// # Safety
///
/// Called by Windows (a hook set by `hook_shows`) on the takeover thread.
unsafe extern "system" fn on_folder_window_shown(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if hwnd.0.is_null() || object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    if class_name(hwnd) != EXPLORER_CLASS {
        return;
    }
    let now = Instant::now();
    let target = EARLY.with(|early| {
        let mut early = early.try_borrow_mut().ok()?;
        early.as_mut()?.take_expected(hwnd.0 as isize, now)
    });
    let Some(target) = target else {
        return;
    };
    // Noted before it is hidden: a window hidden without the note would never be shown again.
    let noted = PRE_HIDDEN.with(|hidden| {
        hidden
            .try_borrow_mut()
            .map(|mut hidden| hidden.push((hwnd.0 as isize, now)))
            .is_ok()
    });
    if !noted {
        return;
    }
    // Ignored: a window that doesn't hide is only on screen until the watcher hides it.
    // SAFETY: asynchronous post to a window handle.
    let _ = unsafe { ShowWindowAsync(hwnd, SW_HIDE) };
    log::info!(
        "takeover: early: hid window {:x} (CabinetWClass of explorer.exe {}) as it showed, for \
         {target:?}, which a launcher Arke could not end asked for",
        hwnd.0 as isize,
        window_pid(hwnd)
    );
    wake_loop();
}

/// Whether `hwnd` was hidden as it showed and waits for the watcher.
fn is_pre_hidden(hwnd: isize) -> bool {
    PRE_HIDDEN.with(|hidden| {
        hidden
            .try_borrow()
            .is_ok_and(|hidden| hidden.iter().any(|&(h, _)| h == hwnd))
    })
}

/// The watcher is done with `hwnd`: no longer noted as hidden as it showed, and shown again when
/// it was and the watcher `left` it to File Explorer.
fn finish_pre_hidden(hwnd: isize, left: bool) {
    let was = PRE_HIDDEN.with(|hidden| {
        let Ok(mut hidden) = hidden.try_borrow_mut() else {
            return false;
        };
        let before = hidden.len();
        hidden.retain(|&(h, _)| h != hwnd);
        hidden.len() != before
    });
    if was && left {
        log::info!("takeover: leaving window {hwnd:x} to File Explorer, showing it again");
        // SAFETY: asynchronous post to a window handle; harmless if it is gone.
        let _ = unsafe { ShowWindowAsync(HWND(hwnd as *mut _), SW_SHOWNA) };
    }
}

/// Shows again every window hidden as it showed that the watcher never picked up (`watched` says
/// which ones it has) within [`VIEW_TIMEOUT`], as long as it waits for any window's view.
fn show_unclaimed_pre_hidden(watched: impl Fn(isize) -> bool, now: Instant) {
    let overdue: Vec<isize> = PRE_HIDDEN.with(|hidden| {
        let Ok(mut hidden) = hidden.try_borrow_mut() else {
            return Vec::new();
        };
        if hidden.is_empty() {
            return Vec::new();
        }
        let mut overdue = Vec::new();
        hidden.retain(|&(hwnd, at)| {
            let keep = watched(hwnd) || now.saturating_duration_since(at) <= VIEW_TIMEOUT;
            if !keep {
                overdue.push(hwnd);
            }
            keep
        });
        overdue
    });
    for hwnd in overdue {
        log::info!(
            "takeover: window {hwnd:x}, hidden as it showed, never reached the watcher; showing it \
             again"
        );
        // SAFETY: asynchronous post to a window handle; harmless if it is gone.
        let _ = unsafe { ShowWindowAsync(HWND(hwnd as *mut _), SW_SHOWNA) };
    }
}

/// Every window still hidden as it showed, no longer noted (the takeover thread is ending).
fn take_all_pre_hidden() -> Vec<isize> {
    PRE_HIDDEN.with(|hidden| {
        hidden.try_borrow_mut().map_or_else(
            |_| Vec::new(),
            |mut hidden| hidden.drain(..).map(|(hwnd, _)| hwnd).collect(),
        )
    })
}

/// What the log says, for a window the watcher takes, about the last File Explorer launcher the
/// early path left alone (used up here, so it is told once).
fn early_left_note() -> String {
    let left = EARLY.with(|early| {
        let mut early = early.try_borrow_mut().ok()?;
        Some(early.as_mut()?.left.take())
    });
    match left {
        None => "early path off".to_owned(),
        Some(left) => left_text(left.as_ref(), Instant::now()),
    }
}

/// The words of [`early_left_note`] for the launcher `left` alone, at `now`.
fn left_text(left: Option<&Left>, now: Instant) -> String {
    let Some(left) = left else {
        return "no File Explorer launcher was left alone before it (it came without one, or from \
                one Arke ended after it had handed over)"
            .to_owned();
    };
    let args = if left.args.is_empty() {
        String::new()
    } else {
        format!(" {}", left.args)
    };
    format!(
        "the last launcher left alone, {} ms before, was explorer.exe {}{args}: {}",
        now.saturating_duration_since(left.at).as_millis(),
        left.pid,
        left.why
    )
}

/// What Arke does when the shell's own process shows one of its windows (#2324).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellShow {
    /// A window the shell keeps hidden for itself and never shows on purpose: hidden again.
    HideAgain,
    /// File Explorer's Progress window, which the shell shows on purpose while files are copied:
    /// only logged.
    Note,
    /// Anything else: not looked at.
    Ignore,
}

/// [`ShellShow`] for a window of class `class`.
fn shell_show(class: &str) -> ShellShow {
    match class {
        "MS_WebcheckMonitor" => ShellShow::HideAgain,
        "OperationStatusWindow" => ShellShow::Note,
        _ => ShellShow::Ignore,
    }
}

/// The hook on the shell's own windows being shown, and the shell process it is for.
struct ShellShows {
    _hook: WinEventHook,
    pid: u32,
}

/// Keeps the hook on the shell's windows ([`on_shell_window_shown`]) on the shell running now:
/// set at the start, and again for a new shell process after Explorer restarted. Only the shell's
/// own events reach Arke through it.
fn follow_shell(current: &mut Option<ShellShows>) {
    let pid = shell_pid();
    if current.as_ref().map(|shows| shows.pid) == pid {
        return;
    }
    *current = pid.and_then(|pid| {
        let hook = hook_shows(pid, on_shell_window_shown)?;
        log::info!("takeover: watching the shell's hidden windows (explorer.exe {pid})");
        Some(ShellShows { _hook: hook, pid })
    });
}

/// Every window the shell shows: one of its hidden windows that came on screen is named in the log
/// with the threads involved, and hidden again if it is never shown on purpose (#2324).
///
/// # Safety
///
/// Called by Windows (the hook set by `follow_shell`) on the takeover thread.
unsafe extern "system" fn on_shell_window_shown(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    event_thread: u32,
    _: u32,
) {
    if hwnd.0.is_null() || object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let class = class_name(hwnd);
    let what = shell_show(&class);
    if what == ShellShow::Ignore {
        return;
    }
    if what == ShellShow::HideAgain {
        // Ignored: a window that doesn't hide stays as Windows left it.
        // SAFETY: asynchronous post to a window handle.
        let _ = unsafe { ShowWindowAsync(hwnd, SW_HIDE) };
    }
    // SAFETY: only reads the window's thread id.
    let window_thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
    // SAFETY: a NUL-terminated literal.
    let taskbar_thread = unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) }
        .ok()
        // SAFETY: only reads the window's thread id.
        .map(|bar| unsafe { GetWindowThreadProcessId(bar, None) });
    let last_request = *LAST_FOLDER_REQUEST.lock();
    let since_request = last_request.map(|at| at.elapsed());
    log::info!(
        "takeover: {}",
        shell_shown_text(
            &class,
            hwnd.0 as isize,
            what,
            (window_thread, event_thread, taskbar_thread),
            since_request
        )
    );
}

/// The log line of [`on_shell_window_shown`]: `threads` are the window's own, the one that showed
/// it and the taskbar's; `since_request` how long before a folder last came through the folder
/// verb.
fn shell_shown_text(
    class: &str,
    hwnd: isize,
    what: ShellShow,
    threads: (u32, u32, Option<u32>),
    since_request: Option<Duration>,
) -> String {
    let (window, shown_from, taskbar) = threads;
    let taskbar = taskbar.map_or_else(|| "no taskbar".to_owned(), |t| format!("taskbar {t}"));
    let since = since_request.map_or_else(
        || "no folder came through the folder verb before".to_owned(),
        |since| {
            format!(
                "{} ms after a folder last came through the folder verb",
                since.as_millis()
            )
        },
    );
    let done = match what {
        ShellShow::HideAgain => "hiding it again",
        ShellShow::Note | ShellShow::Ignore => "left alone",
    };
    format!(
        "the shell showed its window {class} {hwnd:x} (threads: its own {window}, shown from \
         {shown_from}, {taskbar}), {since}; {done}"
    )
}

/// Shows in File Explorer what Arke could not open. Started by Arke, so neither path takes it back
/// (`reveal_in_explorer` notes it for the watcher). A Recycle Bin window goes to the watcher, which
/// asks Arke once more and shows the window if that fails too.
fn reopen_in_explorer(target: &Target, select: &[String]) {
    log::info!("takeover: early: Arke could not open {target:?}, opening it in File Explorer");
    let (path, select) = match target {
        Target::Folder(folder) => match select.first() {
            Some(name) => (folder.join(name), true),
            None => (folder.clone(), false),
        },
        Target::RecycleBin => (PathBuf::from("shell:RecycleBinFolder"), false),
        Target::Home => return,
    };
    if let Err(err) = reveal_in_explorer(&path, select) {
        log::info!("takeover: early: File Explorer did not start either: {err}");
    }
}

/// Shows `path` in a File Explorer window (`select`: its folder, with it selected), which "Open
/// folders in Arke" leaves alone. Background thread.
pub fn reveal_in_explorer(path: &Path, select: bool) -> Result<(), PlatformError> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    debug_assert!(!arke_core::fs::is_ui_thread());
    // This Explorer window is wanted; "Open folders in Arke" must leave it alone.
    note_reveal(path, select);
    let quoted = format!("\"{}\"", path.display());
    let params = if select {
        format!("/select,{quoted}")
    } else {
        quoted
    };
    let file = windows::core::HSTRING::from("explorer.exe");
    let params = windows::core::HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info are valid for the call. Only launches explorer.exe.
    Ok(unsafe { ShellExecuteExW(&raw mut info) }?)
}

/// What text typed in the path bar names in the shell's namespace (#504).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// A place that is not a file-system folder (Control Panel and its pages, a virtual `shell:`
    /// folder, a `::{CLSID}` object): its desktop-absolute parsing name, and the place itself.
    Shell(String, ItemId),
    /// A file-system folder or file.
    FileSystem,
    /// Its first names are a place of the shell's, a later one is nowhere in it (a page Windows
    /// lists nowhere, a typo): a place was meant, and isn't there.
    Missing,
    /// Not a place the shell knows.
    Unknown,
}

/// The text last asked about and what it named: the path bar asks whether text is a place, then
/// opens it, and walking the namespace twice would double the wait.
static LAST_PLACE: LazyLock<Mutex<Option<(String, Place)>>> = LazyLock::new(Mutex::default);

/// The most names a typed place is walked through.
const PLACE_DEPTH: usize = 16;

/// What `text` names (#504). The shell parses `shell:...`, `::{CLSID}` and file-system paths
/// itself. A place typed as File Explorer's address bar shows it (`Control Panel\Hardware and
/// Sound`, in the language Windows shows) it doesn't, so that is walked a name at a time, as the
/// address bar does: each name among the items of the place before it, by their display names,
/// else as that place parses it. Reads the namespace only; nothing is opened or changed.
/// Background thread.
fn shell_place(text: &str) -> Place {
    debug_assert!(!arke_core::fs::is_ui_thread());
    if let Some((typed, place)) = LAST_PLACE.lock().as_ref()
        && typed == text
    {
        return place.clone();
    }
    // SAFETY: initializes COM on this thread; undone below when it succeeded (it fails when the
    // thread is set up another way already, which is as good).
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let place = parsed_place(text).unwrap_or_else(|| walked_place(text));
    if com.is_ok() {
        // SAFETY: pairs with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    *LAST_PLACE.lock() = Some((text.to_owned(), place.clone()));
    place
}

/// An absolute or relative item ID list the shell allocated, freed on drop.
struct IdList(*mut windows::Win32::UI::Shell::Common::ITEMIDLIST);

impl Drop for IdList {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
            unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
        }
    }
}

/// What the absolute ID list `list` is. `None` when the shell can't say.
fn place_of(list: &IdList) -> Option<Place> {
    // SAFETY: a valid absolute id list, alive through the call.
    let item: IShellItem = unsafe { SHCreateItemFromIDList(list.0.cast_const()) }.ok()?;
    // SAFETY: a valid interface pointer.
    let flags = unsafe { item.GetAttributes(SFGAO_FILESYSTEM) }.unwrap_or_default();
    if flags.0 & SFGAO_FILESYSTEM.0 != 0 {
        return Some(Place::FileSystem);
    }
    // SAFETY: a valid interface pointer; the string is ours and freed below.
    let name = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }.ok()?;
    // SAFETY: name is the NUL-terminated string just returned, not freed yet.
    let parsing = unsafe { name.to_string() }.ok();
    // SAFETY: allocated by the shell with the COM task allocator; freed once, here.
    unsafe { CoTaskMemFree(Some(name.0.cast_const().cast())) };
    // SAFETY: a valid absolute id list, alive through the call.
    let id = unsafe { ItemId::copy(list.0.cast_const()) };
    Some(Place::Shell(parsing?, id?))
}

/// What the shell parses `text` as, `None` when it can't. COM must be initialized.
fn parsed_place(text: &str) -> Option<Place> {
    use windows::Win32::UI::Shell::SHParseDisplayName;
    let name = arke_core::wide(text);
    let mut list = IdList(std::ptr::null_mut());
    // SAFETY: name is NUL-terminated; the list receives an allocated id list, freed on drop.
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut list.0, 0, None) }.ok()?;
    if list.0.is_null() {
        return None;
    }
    place_of(&list)
}

/// `text` walked a name at a time from the desktop, by display names ([`shell_place`]). COM must
/// be initialized.
fn walked_place(text: &str) -> Place {
    use windows::Win32::UI::Shell::{ILCombine, IShellFolder, SHGetDesktopFolder};
    let names: Vec<&str> = text
        .split(['\\', '/'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() || names.len() > PLACE_DEPTH {
        return Place::Unknown;
    }
    // SAFETY: no arguments; COM is initialized by the caller.
    let Ok(mut folder) = (unsafe { SHGetDesktopFolder() }) else {
        return Place::Unknown;
    };
    let mut item = IdList(std::ptr::null_mut());
    for (ix, name) in names.iter().enumerate() {
        let Some(child) = child_named(&folder, name) else {
            return if ix == 0 {
                Place::Unknown
            } else {
                Place::Missing
            };
        };
        let first = (!item.0.is_null()).then_some(item.0.cast_const());
        // SAFETY: both lists are valid (no first one is the desktop itself); the result is a new
        // allocation, owned by the new item.
        let combined = unsafe { ILCombine(first, Some(child.0.cast_const())) };
        if combined.is_null() {
            return Place::Unknown;
        }
        item = IdList(combined);
        if ix + 1 < names.len() {
            // SAFETY: child is a valid relative id list of `folder`, alive through the call.
            match unsafe { folder.BindToObject::<_, IShellFolder>(child.0.cast_const(), None) } {
                Ok(next) => folder = next,
                Err(_) => return Place::Missing,
            }
        }
    }
    place_of(&item).unwrap_or(Place::Unknown)
}

/// The item of `folder` named `name` (any case): one it lists under that display name, else one
/// it parses by that name. `None` when it has none.
fn child_named(folder: &windows::Win32::UI::Shell::IShellFolder, name: &str) -> Option<IdList> {
    use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
    use windows::Win32::UI::Shell::{
        IEnumIDList, SHCONTF_FOLDERS, SHCONTF_NONFOLDERS, SHGDN_INFOLDER, StrRetToStrW,
    };
    let wanted = name.to_lowercase();
    let mut list: Option<IEnumIDList> = None;
    let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0).cast_unsigned();
    // SAFETY: list is a valid out pointer.
    let listed = unsafe { folder.EnumObjects(HWND::default(), flags, &raw mut list) }.is_ok();
    if listed && let Some(list) = list {
        loop {
            let mut child = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut got = 0u32;
            // SAFETY: one slot to fill and a count, both ours; the child id is freed on drop.
            if unsafe { list.Next(&mut child, Some(&raw mut got)) }.is_err() || got == 0 {
                break;
            }
            let child = IdList(child[0]);
            let mut shown = STRRET::default();
            let mut text = PWSTR::null();
            // SAFETY: child is a valid child id of folder; the out pointers are ours.
            let named = unsafe { folder.GetDisplayNameOf(child.0, SHGDN_INFOLDER, &raw mut shown) }
                .is_ok()
                // SAFETY: as above; StrRetToStrW frees the STRRET's own string.
                && unsafe { StrRetToStrW(&raw mut shown, Some(child.0.cast_const()), &raw mut text) }
                    .is_ok();
            if !named {
                continue;
            }
            // SAFETY: a NUL-terminated string the call allocated.
            let display = unsafe { text.to_string() }.ok();
            // SAFETY: allocated with CoTaskMemAlloc for this caller; not used after this.
            unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
            if display.is_some_and(|display| display.to_lowercase() == wanted) {
                return Some(child);
            }
        }
    }
    // A place the folder doesn't list may still be one it parses by name.
    let mut child = IdList(std::ptr::null_mut());
    // SAFETY: the name is NUL-terminated; child receives an id list, freed on drop.
    unsafe {
        folder.ParseDisplayName(
            HWND::default(),
            None,
            &windows::core::HSTRING::from(name),
            None,
            &raw mut child.0,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    (!child.0.is_null()).then_some(child)
}

/// Whether the path bar should hand `text` to File Explorer (#504): it names a place of the
/// shell's that is not a file-system folder, or starts like one and then names something not in
/// it ([`open_namespace_in_explorer`] reports that). `false` for a file-system path and for text
/// that names nothing (a command). Reads the namespace only. Background thread.
pub fn is_shell_namespace_path(text: &str) -> bool {
    matches!(shell_place(text), Place::Shell(..) | Place::Missing)
}

/// Opens `target` (a Control Panel path as File Explorer shows it, `shell:...`, `::{CLSID}`) in
/// File Explorer, past the folder verb ([`super::to_explorer`]); if that can't be, by starting
/// `explorer.exe` with the shell's own parsing name, which is all it understands. A path whose
/// last names are nowhere fails with "not found". What is opened is not a file-system folder, so
/// "Open folders in Arke" leaves it alone. Background thread.
pub fn open_namespace_in_explorer(target: &str) -> Result<(), PlatformError> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    debug_assert!(!arke_core::fs::is_ui_thread());
    let place = shell_place(target);
    let target = match &place {
        Place::Shell(_, id) if id.clone().open() => return Ok(()),
        Place::Shell(parsing, _) => parsing.as_str(),
        Place::Missing => {
            return Err(windows::core::Error::from(ERROR_FILE_NOT_FOUND.to_hresult()).into());
        }
        Place::FileSystem | Place::Unknown => target,
    };
    let file = windows::core::HSTRING::from("explorer.exe");
    let params = windows::core::HSTRING::from(format!("\"{target}\""));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the string pointers in info are valid for the call. Only launches explorer.exe.
    Ok(unsafe { ShellExecuteExW(&raw mut info) }?)
}

/// The process of the shell's desktop window; `None` when no shell runs.
fn shell_pid() -> Option<u32> {
    // SAFETY: plain Win32 call.
    let shell = unsafe { GetShellWindow() };
    if shell.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: the out pointer is valid; a window already gone gives 0.
    unsafe { GetWindowThreadProcessId(shell, Some(&raw mut pid)) };
    (pid != 0).then_some(pid)
}

/// The id of the process that started `process`.
fn parent_pid(process: &Process) -> Option<u32> {
    let mut info = PROCESS_BASIC_INFORMATION {
        ExitStatus: NTSTATUS(0),
        PebBaseAddress: std::ptr::null_mut(),
        AffinityMask: 0,
        BasePriority: 0,
        UniqueProcessId: 0,
        InheritedFromUniqueProcessId: 0,
    };
    // SAFETY: `info` is writable for its size; the handle has query access.
    let status = unsafe {
        NtQueryInformationProcess(
            *process.0,
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status.0 < 0 {
        return None;
    }
    u32::try_from(info.InheritedFromUniqueProcessId).ok()
}

/// The command line `process` was started with.
fn command_line(process: &Process) -> Option<String> {
    // A UNICODE_STRING followed by the text it points to; u64 keeps it aligned.
    let mut buf = vec![0u64; 512];
    for _ in 0..2 {
        let bytes = u32::try_from(buf.len() * 8).ok()?;
        let mut needed = 0u32;
        // SAFETY: `buf` is writable for `bytes` bytes; the handle has query access.
        let status = unsafe {
            NtQueryInformationProcess(
                *process.0,
                ProcessCommandLineInformation,
                buf.as_mut_ptr().cast(),
                bytes,
                &raw mut needed,
            )
        };
        if status.0 >= 0 {
            // SAFETY: on success `buf` starts with a UNICODE_STRING (it is large and aligned
            // enough).
            let string = unsafe { &*buf.as_ptr().cast::<UNICODE_STRING>() };
            let start = buf.as_ptr().addr() + size_of::<UNICODE_STRING>();
            let end = buf.as_ptr().addr() + buf.len() * 8;
            let text = string.Buffer.0.addr();
            let len = usize::from(string.Length);
            if string.Buffer.is_null()
                || text < start
                || text.saturating_add(len) > end
                || !text.is_multiple_of(2)
            {
                return None;
            }
            // SAFETY: the text was just checked to lie within `buf`, aligned, and `buf` outlives
            // the copy below.
            let text = unsafe { std::slice::from_raw_parts(string.Buffer.0, len / 2) };
            return Some(String::from_utf16_lossy(text));
        }
        if needed <= bytes || needed > COMMAND_LINE_MAX {
            return None;
        }
        buf.resize((needed as usize).div_ceil(8), 0);
    }
    None
}

/// When `process` started, in FILETIME ticks (100 ns since 1601, UTC).
fn process_created(process: &Process) -> Option<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the out pointers are valid; the handle has query access.
    unsafe {
        GetProcessTimes(
            *process.0,
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    }
    .ok()?;
    Some(ticks(created))
}

/// A FILETIME as one number.
fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// Whether the process `process` names has ended (its id can be reused once the handle closes).
fn exited(process: &Process) -> bool {
    let mut code = 0u32;
    // SAFETY: valid out pointer; the handle has query access.
    let read = unsafe { GetExitCodeProcess(*process.0, &raw mut code) };
    // A process that ended with exit code 259 counts as running: kept a little longer, harmless.
    read.is_err() || code != STILL_ACTIVE
}

/// What `path` is, looked at only on local drives. A network path is not touched at all
/// ([`OnDisk::Network`]): its server could keep the takeover thread (and the launcher) waiting, so
/// Arke checks it after the launcher is ended. Other drives (CD drives, unassigned letters) are
/// [`OnDisk::Unknown`] and left to the watcher.
fn on_disk(path: &Path) -> OnDisk {
    match how_to_look(path, drive_type) {
        Look::Disk => match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => OnDisk::Folder,
            Ok(_) => OnDisk::File,
            Err(_) => OnDisk::Unknown,
        },
        Look::Network => OnDisk::Network,
        Look::Skip => OnDisk::Unknown,
    }
}

/// How [`on_disk`] treats a path, from its text and its drive's type alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// A local drive that answers at once: looked at.
    Disk,
    /// A share or a mapped network drive: taken without looking.
    Network,
    /// Neither: not looked at, not taken.
    Skip,
}

/// [`Look`] for `path`; `drive_type` gives `GetDriveTypeW`'s answer for a drive letter (asked only
/// for `X:\...` paths).
fn how_to_look(path: &Path, drive_type: impl FnOnce(u8) -> u32) -> Look {
    let bytes = path.as_os_str().as_encoded_bytes();
    if let Some(rest) = bytes.strip_prefix(br"\\") {
        // `\\?\` and `\\.\` are device paths, not shares (`classify` refuses them anyway).
        return if rest.starts_with(b"?") || rest.starts_with(b".") {
            Look::Skip
        } else {
            Look::Network
        };
    }
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Look::Skip;
    }
    match drive_type(bytes[0]) {
        DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_RAMDISK => Look::Disk,
        DRIVE_REMOTE => Look::Network,
        _ => Look::Skip,
    }
}

/// Whether `path` is on a drive letter Windows says nothing about here: a program's own drive,
/// shown only to the programs it lets in. File Explorer may be one of them while Arke isn't, so
/// Arke looks at the folder before File Explorer's window on it is closed.
fn drive_not_seen(path: &Path, drive_type: impl FnOnce(u8) -> u32) -> bool {
    // `GetDriveTypeW`: DRIVE_UNKNOWN and DRIVE_NO_ROOT_DIR.
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(drive_type(bytes[0]), 0 | 1)
}

/// Whether File Explorer is to open the folder `path`: it is on a program's own drive that Arke
/// can't read ([`drive_not_seen`]), so opened here it would only say that access is denied. File
/// Explorer's window on it isn't taken over then. Asked again for every folder, so Arke opens them
/// once the program lets it in; any other folder costs one look at its drive's type. Background
/// thread: the drive may take a while to refuse.
pub fn only_explorer_reads(path: &Path) -> bool {
    // SAFETY: takes nothing and reads the drive letters in use.
    let letters = unsafe { GetLogicalDrives() };
    let kept = kept_from_arke(path, letters, drive_type, |p| std::fs::read_dir(p).is_err());
    if kept {
        note_reveal(path, false);
    }
    kept
}

/// [`only_explorer_reads`] for the drive letters in use `letters` (bit 0 is `A:`). A letter no
/// drive has is Arke's to report.
fn kept_from_arke(
    path: &Path,
    letters: u32,
    drive_type: impl FnOnce(u8) -> u32,
    refused: impl FnOnce(&Path) -> bool,
) -> bool {
    let in_use = |letter: u8| {
        letter.is_ascii_alphabetic() && letters & (1 << (letter.to_ascii_uppercase() - b'A')) != 0
    };
    drive_not_seen(path, drive_type)
        && path
            .as_os_str()
            .as_encoded_bytes()
            .first()
            .is_some_and(|letter| in_use(*letter))
        && refused(path)
}

/// `GetDriveTypeW` for the drive `letter`.
fn drive_type(letter: u8) -> u32 {
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` is NUL-terminated. GetDriveTypeW reads local mount info only.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }
}

/// `<windows_dir>explorer.exe` or `<windows_dir>SysWOW64\explorer.exe`, ignoring case;
/// `windows_dir` is lowercase and ends in `\`.
fn is_explorer_image(image: &[u16], windows_dir: &[u16]) -> bool {
    let (Some(dir), Some(rest)) = (
        image.get(..windows_dir.len()),
        image.get(windows_dir.len()..),
    ) else {
        return false;
    };
    dir.iter().zip(windows_dir).all(|(&a, &b)| lower(a) == b)
        && (eq_ignore_case(rest, "explorer.exe") || eq_ignore_case(rest, r"syswow64\explorer.exe"))
}

/// `text` is the lowercase ASCII `ascii`, ignoring case.
fn eq_ignore_case(text: &[u16], ascii: &str) -> bool {
    text.len() == ascii.len()
        && text
            .iter()
            .zip(ascii.bytes())
            .all(|(&c, b)| lower(c) == u16::from(b))
}

/// ASCII lowercase of one UTF-16 unit.
const fn lower(c: u16) -> u16 {
    if matches!(c, 0x41..=0x5A) {
        c + 0x20
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #504: Control Panel typed by the name Windows shows for it (in whatever language this
    /// Windows shows) is found by walking the desktop's items, as File Explorer's address bar does,
    /// and comes out as the shell's own parsing name; a page under it that isn't there is
    /// "missing", and a name that is nowhere is unknown (a command).
    #[test]
    fn places_are_found_by_the_names_windows_shows() {
        use windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY;
        // SAFETY: initializes COM on this test thread; undone at the end when it succeeded.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // Control Panel as the desktop holds it (its category view; `shell:ControlPanelFolder` is
        // "All Control Panel Items" under it).
        let panel = "::{26EE0668-A00A-44D7-9371-BEB064C98683}";
        let parsed = parsed_place(panel);
        let Some(Place::Shell(parsing, _)) = parsed else {
            panic!("Control Panel parses: {parsed:?}");
        };
        let wide = arke_core::wide(panel);
        let mut list = IdList(std::ptr::null_mut());
        // SAFETY: NUL-terminated; the list is freed on drop.
        unsafe {
            windows::Win32::UI::Shell::SHParseDisplayName(
                PCWSTR(wide.as_ptr()),
                None,
                &raw mut list.0,
                0,
                None,
            )
        }
        .expect("parses");
        // SAFETY: a valid absolute id list.
        let item: IShellItem =
            unsafe { SHCreateItemFromIDList(list.0.cast_const()) }.expect("an item");
        // SAFETY: a valid interface pointer; the string is freed below.
        let shown = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.expect("a name");
        // SAFETY: the NUL-terminated string just returned.
        let name = unsafe { shown.to_string() }.expect("text");
        // SAFETY: allocated by the shell for this caller; freed once.
        unsafe { CoTaskMemFree(Some(shown.0.cast_const().cast())) };

        for (typed, why) in [
            (name.clone(), "as shown"),
            (name.to_uppercase(), "any case"),
        ] {
            let walked = walked_place(&typed);
            assert!(
                matches!(&walked, Place::Shell(found, _) if *found == parsing),
                "{why}: {walked:?}"
            );
        }
        assert_eq!(
            walked_place(&format!(r"{name}\arke-no-such-page-504")),
            Place::Missing
        );
        assert_eq!(walked_place("arke-no-such-place-504"), Place::Unknown);
        assert_eq!(walked_place(r"notepad C:\a.txt"), Place::Unknown);
        if com.is_ok() {
            // SAFETY: pairs with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }

    #[test]
    fn only_file_explorer_in_the_windows_folder_counts() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let dir = wide(r"c:\windows\");
        assert!(is_explorer_image(&wide(r"C:\Windows\explorer.exe"), &dir));
        assert!(is_explorer_image(&wide(r"C:\WINDOWS\EXPLORER.EXE"), &dir));
        assert!(is_explorer_image(
            &wide(r"C:\Windows\SysWOW64\explorer.exe"),
            &dir
        ));
        assert!(!is_explorer_image(&wide(r"C:\Tools\explorer.exe"), &dir));
        assert!(!is_explorer_image(
            &wide(r"C:\Windows\System32\explorer.exe.bak"),
            &dir
        ));
        assert!(!is_explorer_image(&wide(r"C:\Windows\notepad.exe"), &dir));
        assert!(!is_explorer_image(&wide(r"C:\Win"), &dir));
    }

    fn early() -> (Early, flume::Receiver<OpenRequest>) {
        let (tx, rx) = flume::unbounded();
        let early = Early {
            tx,
            test_root: None,
            windows_dir: Vec::new(),
            ours: None,
            hooked: 0,
            judged: takeover::Judged::default(),
            thread: 0,
            next_serial: 0,
            given_back: takeover::GivenBack::default(),
            pending: Vec::new(),
            expected: None,
            expect_hook: None,
            left: None,
        };
        (early, rx)
    }

    fn pending(target: &Target, since: Instant) -> (Pending, flume::Sender<bool>) {
        let (reply, answer) = flume::bounded(1);
        let pending = Pending {
            target: target.clone(),
            select: vec!["a.txt".to_owned()],
            reply: answer,
            since,
            unchecked: false,
        };
        (pending, reply)
    }

    /// A handle to Arke's own process, which stands in for one the hook saw.
    fn own_process() -> Process {
        // SAFETY: a query-only handle to this process, closed when it drops.
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, std::process::id()) };
        let handle = handle.expect("this process can be opened");
        // SAFETY: OpenProcess just opened this handle for us; Owned closes it once.
        Process(unsafe { Owned::new(handle) })
    }

    /// #2324: of the shell's own windows, only the one it never shows on purpose is hidden again;
    /// the Progress window, shown on purpose while files are copied, is only logged.
    #[test]
    fn only_a_window_the_shell_never_shows_is_hidden_again() {
        assert_eq!(shell_show("MS_WebcheckMonitor"), ShellShow::HideAgain);
        assert_eq!(shell_show("OperationStatusWindow"), ShellShow::Note);
        for class in [
            "CabinetWClass",
            "Shell_TrayWnd",
            "#32770",
            "",
            "ms_webcheckmonitor",
        ] {
            assert_eq!(shell_show(class), ShellShow::Ignore, "{class}");
        }
    }

    #[test]
    fn the_shell_window_line_names_the_class_and_the_threads() {
        let line = shell_shown_text(
            "MS_WebcheckMonitor",
            0x1a2b,
            ShellShow::HideAgain,
            (10, 11, Some(10)),
            Some(Duration::from_millis(140)),
        );
        assert_eq!(
            line,
            "the shell showed its window MS_WebcheckMonitor 1a2b (threads: its own 10, shown from \
             11, taskbar 10), 140 ms after a folder last came through the folder verb; hiding it \
             again"
        );
        let line = shell_shown_text(
            "OperationStatusWindow",
            0x10,
            ShellShow::Note,
            (3, 3, None),
            None,
        );
        assert!(line.ends_with("no folder came through the folder verb before; left alone"));
        assert!(line.contains("no taskbar"));
    }

    /// #2253: the window of a launcher Arke could not end is hidden as it shows: only a File
    /// Explorer window created after it was expected, only once, and not after the watcher would
    /// have given up on it; then the hook goes.
    #[test]
    fn a_launchers_window_is_expected_once_and_not_for_long() {
        let (mut early, _rx) = early();
        let t0 = Instant::now();
        let target = Target::Folder(PathBuf::from(r"C:\Work"));
        assert_eq!(early.take_expected(1, t0), None, "nothing expected");
        early.note_expected(target.clone(), t0);
        early.note_created(2);
        assert_eq!(
            early.take_expected(1, t0),
            None,
            "a window from before is never hidden"
        );
        assert_eq!(early.take_expected(2, t0), Some(target.clone()));
        assert_eq!(early.take_expected(2, t0), None, "once");

        early.note_expected(target, t0);
        early.note_created(3);
        let late = t0 + VIEW_TIMEOUT + Duration::from_millis(1);
        assert_eq!(early.take_expected(3, late), None, "too late");
        assert!(early.poll(t0).is_empty());
        assert!(early.expected.is_some(), "still expected in time");
        assert!(early.poll(late).is_empty());
        assert!(
            early.expected.is_none(),
            "given up with the watcher's own wait"
        );
        assert!(early.expect_hook.is_none());
    }

    #[test]
    fn the_watchers_line_says_what_the_early_path_left() {
        let t0 = Instant::now();
        let left = Left {
            pid: 42,
            args: r#"/select,"D:/Wallpapers/a.jpg""#.to_owned(),
            why: "arguments the early path doesn't read",
            at: t0,
        };
        assert_eq!(
            left_text(Some(&left), t0 + Duration::from_millis(700)),
            r#"the last launcher left alone, 700 ms before, was explorer.exe 42 /select,"D:/Wallpapers/a.jpg": arguments the early path doesn't read"#
        );
        let bare = Left {
            args: String::new(),
            ..left
        };
        assert!(left_text(Some(&bare), t0).contains("explorer.exe 42: "));
        assert!(left_text(None, t0).starts_with("no File Explorer launcher was left alone"));
    }

    #[test]
    fn what_arke_could_not_open_goes_back_to_explorer_once() {
        let (mut early, _rx) = early();
        let t0 = Instant::now();
        let target = Target::Folder(PathBuf::from(r"C:\Work"));
        let (p, reply) = pending(&target, t0);
        early.pending.push(p);
        assert!(early.poll(t0).is_empty(), "no answer yet");
        assert!(reply.send(false).is_ok());
        assert_eq!(
            early.poll(t0),
            vec![(target.clone(), vec!["a.txt".to_owned()])]
        );
        assert!(early.pending.is_empty());
        assert!(
            early.given_back.take(&target),
            "the launcher that reopens it is left alone"
        );
        assert!(!early.given_back.take(&target), "once");
    }

    #[test]
    fn opened_or_unanswered_requests_are_not_given_back() {
        let (mut early, _rx) = early();
        let t0 = Instant::now();
        let opened = Target::RecycleBin;
        let silent = Target::Folder(PathBuf::from(r"C:\Slow"));
        let gone = Target::Folder(PathBuf::from(r"C:\Gone"));
        let (p, opened_reply) = pending(&opened, t0);
        early.pending.push(p);
        let (p, _silent_reply) = pending(&silent, t0);
        early.pending.push(p);
        let (p, gone_reply) = pending(&gone, t0);
        early.pending.push(p);
        assert!(opened_reply.send(true).is_ok());
        drop(gone_reply);
        let failed = early.poll(t0 + OPEN_TIMEOUT + Duration::from_millis(1));
        assert_eq!(failed, vec![(gone.clone(), vec!["a.txt".to_owned()])]);
        assert!(early.pending.is_empty());
        assert!(!early.given_back.take(&opened));
        assert!(!early.given_back.take(&silent));
        assert!(early.given_back.take(&gone), "Arke dropped it: given back");
    }

    /// #285: a network folder nobody looked at that Arke doesn't answer in time goes back to File
    /// Explorer (a sleeping server is then File Explorer's to wait on); a local one is only
    /// dropped, as before. Dropping the pending request tells Arke not to open it any more.
    #[test]
    fn an_unchecked_request_without_an_answer_in_time_is_given_back() {
        let (mut early, _rx) = early();
        let t0 = Instant::now();
        let network = Target::Folder(PathBuf::from(r"\\nas\share\pic"));
        let local = Target::Folder(PathBuf::from(r"C:\Slow"));
        let (mut p, network_reply) = pending(&network, t0);
        p.unchecked = true;
        early.pending.push(p);
        let (p, local_reply) = pending(&local, t0);
        early.pending.push(p);
        assert!(early.poll(t0 + OPEN_TIMEOUT).is_empty(), "still waiting");
        let failed = early.poll(t0 + OPEN_TIMEOUT + Duration::from_millis(1));
        assert_eq!(failed, vec![(network.clone(), vec!["a.txt".to_owned()])]);
        assert!(early.pending.is_empty());
        assert!(early.given_back.take(&network), "given back");
        assert!(!early.given_back.take(&local), "only dropped");
        assert!(network_reply.is_disconnected(), "Arke sees nobody waits");
        assert!(local_reply.is_disconnected());
    }

    /// #285: shares and mapped network drives are taken without looking; local drives are looked
    /// at; device paths, CD drives and unassigned letters are neither.
    #[test]
    fn only_local_drives_are_looked_at() {
        let look = |path: &str, kind: u32| {
            how_to_look(Path::new(path), |letter| {
                assert!(letter.is_ascii_alphabetic(), "{path}");
                kind
            })
        };
        let no_drive = |path: &str| {
            how_to_look(Path::new(path), |_| -> u32 {
                panic!("{path}: no drive type for a share")
            })
        };
        assert_eq!(no_drive(r"\\nas\share"), Look::Network);
        assert_eq!(no_drive(r"\\192.168.0.56\pic\2026"), Look::Network);
        assert_eq!(no_drive(r"\\wsl$\Ubuntu\home"), Look::Network);
        assert_eq!(no_drive(r"\\wsl.localhost\Ubuntu"), Look::Network);
        assert_eq!(no_drive(r"\\?\C:\dir"), Look::Skip);
        assert_eq!(no_drive(r"\\.\PhysicalDrive0"), Look::Skip);
        assert_eq!(look(r"Z:\share", DRIVE_REMOTE), Look::Network);
        assert_eq!(look(r"Z:\", DRIVE_REMOTE), Look::Network);
        for kind in [DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_RAMDISK] {
            assert_eq!(look(r"C:\dir", kind), Look::Disk, "{kind}");
        }
        // DRIVE_UNKNOWN, DRIVE_NO_ROOT_DIR, DRIVE_CDROM.
        for kind in [0, 1, 5] {
            assert_eq!(look(r"E:\dir", kind), Look::Skip, "{kind}");
        }
        assert_eq!(no_drive(r"C:dir"), Look::Skip);
        assert_eq!(no_drive("dir"), Look::Skip);
    }

    /// A folder File Explorer shows on a drive Arke can't see is looked at before its window goes.
    #[test]
    fn a_drive_nothing_is_known_about_is_looked_at_first() {
        let seen = |kind: u32| !drive_not_seen(Path::new(r"M:\Users\me\Desktop"), |_| kind);
        // DRIVE_UNKNOWN, DRIVE_NO_ROOT_DIR.
        assert!(!seen(0) && !seen(1));
        // DRIVE_CDROM among them: a disc may take seconds to spin up.
        for kind in [DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_RAMDISK, DRIVE_REMOTE, 5] {
            assert!(seen(kind), "{kind}");
        }
        assert!(!drive_not_seen(Path::new(r"\\nas\share"), |_| -> u32 {
            panic!("no drive type for a share")
        }));
    }

    /// A folder on a program's own drive goes to File Explorer only while Arke is refused there.
    #[test]
    fn a_folder_arke_is_refused_on_an_unseen_drive_is_explorers() {
        let m = 1 << 12;
        let folder = Path::new(r"M:\Users\me\Desktop");
        for kind in [0, 1] {
            assert!(kept_from_arke(folder, m, |_| kind, |_| true), "{kind}");
            assert!(
                !kept_from_arke(folder, m, |_| kind, |_| false),
                "{kind}: it reads"
            );
        }
        assert!(
            !kept_from_arke(folder, 0b100, |_| 1, |_| panic!("no such drive")),
            "Arke says that the drive isn't there"
        );
        assert!(!kept_from_arke(
            folder,
            m,
            |_| DRIVE_FIXED,
            |_| panic!("an ordinary drive isn't read first")
        ));
    }

    /// A process whose first window came while the state was in use is noted as left alone, and
    /// a running process stays noted however many others come and go.
    #[test]
    fn a_missed_process_is_left_alone_for_good() {
        let (mut early, _rx) = early();
        let me = std::process::id();
        MISSED.with(|missed| missed.borrow_mut().push(me));
        early.note_missed();
        assert!(early.judged.contains(me));
        early.note_missed();
        assert_eq!(early.judged.len(), 1, "noted once");
        // Processes that couldn't be opened (no handle) are dropped when the list is pruned; this
        // one runs, and its handle is open, so it stays.
        let bound = u32::try_from(takeover::JUDGED_BOUND).unwrap_or(64);
        for pid in 0..3 * bound {
            early.note(0x7FFF_0001 + 2 * pid, None, None);
        }
        assert!(early.judged.contains(me));
        assert!(
            early.judged.len() < usize::try_from(3 * bound).unwrap_or(usize::MAX),
            "{}",
            early.judged.len()
        );
    }

    /// Arke's own process started before any hook it sets: such a File Explorer process is never
    /// ended. Its creation time is read from the same clock as the hook's.
    #[test]
    fn a_process_running_before_the_hook_is_older_than_it() {
        let process = own_process();
        let created = process_created(&process).expect("its start time can be read");
        // SAFETY: plain Win32 call.
        let hooked = ticks(unsafe { GetSystemTimePreciseAsFileTime() });
        assert!(!takeover::started_after(created, hooked));
        assert!(!exited(&process), "it runs");
    }

    /// A process is removed when its end is reported, by its own entry's serial: a report for an
    /// entry that is gone already removes nothing.
    #[test]
    fn an_ended_process_goes_when_its_report_comes() {
        let (mut early, _rx) = early();
        let me = std::process::id();
        early.note(me, None, open_kept(me));
        let serial = early.next_serial.wrapping_sub(1);
        let other = 0x7FFF_0001;
        early.note(other, None, None);
        EARLY.with(|state| *state.borrow_mut() = Some(early));
        let noted = |pid: u32| {
            EARLY.with(|state| {
                state
                    .borrow()
                    .as_ref()
                    .is_some_and(|e| e.judged.contains(pid))
            })
        };
        forget_exited(serial.wrapping_add(100));
        assert!(noted(me) && noted(other), "a stale report removes nothing");
        forget_exited(serial);
        assert!(!noted(me), "gone on its report, not when the list fills");
        assert!(noted(other));
        EARLY.with(|state| state.borrow_mut().take());
    }

    /// The exit wait posts its serial to the thread that registered it, once the handle is
    /// signaled. An event stands in for a process: both are waitable handles.
    #[test]
    fn the_exit_wait_posts_its_serial() {
        use windows::Win32::System::Threading::{CreateEventW, SetEvent};
        use windows::Win32::UI::WindowsAndMessaging::{PM_NOREMOVE, PM_REMOVE, PeekMessageW};
        let mut msg = MSG::default();
        // Ignored: called only to create the queue; whether a message was waiting doesn't matter.
        // SAFETY: valid out pointer; creates this thread's message queue.
        let _ = unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_NOREMOVE) };
        // SAFETY: an unnamed manual-reset event, closed when `event` drops.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) };
        let event = event.expect("an event");
        // SAFETY: CreateEventW just made this handle for us; Owned closes it once.
        let event = Process(unsafe { Owned::new(event) });
        // SAFETY: plain Win32 call.
        let thread = unsafe { GetCurrentThreadId() };
        let wait = watch_exit(&event, thread, 7).expect("the wait is registered");
        // SAFETY: `event` is a valid event handle.
        assert!(unsafe { SetEvent(*event.0) }.is_ok());
        let deadline = Instant::now() + Duration::from_secs(10);
        let serial = loop {
            // SAFETY: valid out pointer; takes only the exit report.
            let got = unsafe {
                PeekMessageW(
                    &raw mut msg,
                    None,
                    WM_PROCESS_EXITED,
                    WM_PROCESS_EXITED,
                    PM_REMOVE,
                )
            };
            if got.as_bool() {
                break msg.wParam.0;
            }
            assert!(Instant::now() < deadline, "no report");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(serial, 7);
        // The wait goes before the handle it waited on.
        drop(wait);
        drop(event);
    }

    /// #1410: a program that lets Arke look but not wait is noted without a wait. Asking the thread
    /// pool to wait on such a handle ended Arke (`0xC000070A`), and with it "open folders in Arke"
    /// and Win+E.
    #[test]
    fn a_process_that_cannot_be_waited_for_is_noted_without_a_wait() {
        assert!(watch_exit(&own_process(), 0, 7).is_none());
        // Arke may wait for itself: that handle is made for it.
        let waitable = open_kept(std::process::id()).expect("this process can be opened");
        assert!(watch_exit(&waitable, 0, 7).is_some());
    }

    /// On a thread without the early path (or with it off) nothing is awaited.
    #[test]
    fn without_the_early_path_nothing_is_awaited() {
        assert!(!early_busy());
    }

    /// #343: with UAC turned off File Explorer and Arke run at the same high level, and Arke takes
    /// the window. Only a level above Arke's, or one it can't read, is left to File Explorer.
    #[test]
    fn only_a_level_above_arkes_is_left_to_explorer() {
        assert!(!leaves_to_explorer(Some(0x3000), Some(0x3000)));
        assert!(!leaves_to_explorer(Some(0x2000), Some(0x2000)));
        assert!(!leaves_to_explorer(Some(0x2000), Some(0x3000)));
        assert!(leaves_to_explorer(Some(0x3000), Some(0x2000)));
        assert!(leaves_to_explorer(None, Some(0x2000)));
        // SAFETY: the pseudo handle of this process needs no closing.
        let ours =
            integrity_level(unsafe { windows::Win32::System::Threading::GetCurrentProcess() });
        assert!(ours.is_some_and(|level| level >= 0x1000), "{ours:?}");
    }

    /// #1410: the log line of a Win+E that went to File Explorer names the program in front only
    /// when it is above Arke's level, where Arke's hook gets none of its keys.
    #[test]
    fn the_program_before_is_named_only_above_arkes_level() {
        let (medium, high) = (Some(0x2000), Some(0x3000));
        assert_eq!(
            used_before_text(Some((high, medium)), Some("Tool.exe")),
            "program in use before (Tool.exe) above Arke's level"
        );
        assert_eq!(
            used_before_text(Some((medium, medium)), None),
            "program in use before not above Arke's level"
        );
        assert_eq!(
            used_before_text(Some((None, medium)), Some("Tool.exe")),
            "program in use before (Tool.exe) of a level Arke can't read, counted as above"
        );
        assert_eq!(
            used_before_text(Some((None, medium)), None),
            "program in use before of a level Arke can't read, counted as above"
        );
        assert_eq!(
            used_before_text(None, None),
            "no program in use before found"
        );
    }

    /// A launcher above Arke's level is logged with what started it, the shell or another program,
    /// and whether Arke would have taken its window at all: one of Home or This PC is left to File
    /// Explorer at any level, so it isn't why File Explorer opened.
    #[test]
    fn a_launcher_above_arkes_level_says_what_started_it() {
        let (medium, high) = (Some(0x2000), Some(0x3000));
        assert_eq!(
            launcher_above_text((high, medium), Some(("Tool.exe", false)), true),
            "launcher above Arke's integrity level (0x3000, Arke 0x2000), started by Tool.exe; \
             Arke would have taken its folder, leaving it"
        );
        assert_eq!(
            launcher_above_text((high, medium), Some(("explorer.exe", true)), false),
            "launcher above Arke's integrity level (0x3000, Arke 0x2000), started by explorer.exe \
             (the shell); a place Arke leaves to File Explorer anyway, leaving it"
        );
        assert_eq!(
            launcher_above_text((None, medium), None, true),
            "launcher of an integrity level Arke can't read, counted as above, started by a \
             program Arke can't name; Arke would have taken its folder, leaving it"
        );
    }
}
