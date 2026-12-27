//! Arke: what the UI thread is busy with, for the app to notice when it stops answering.
//!
//! The UI thread marks each piece of work as it starts it (a window message, a key press
//! translated in the message loop, a foreground task, OLE calling a window's drop target, a step
//! of closing a window) and
//! marks itself idle as the work returns; [`ui_activity`] reads the mark from any other thread.
//! Arke reads it from a background thread and logs work that kept the thread for longer than half
//! a second (`crates/app/src/ui_stall.rs`); while the UI thread idles that thread sleeps in
//! [`wait_for_busy`] instead of polling.
//!
//! A mark is a few atomic stores, a load of one flag and a read of the system's tick count (no
//! lock, no read-modify-write, no allocation; a system call only for the first piece of work after
//! the reader began to wait), so it costs nothing measurable per message. The tick count
//! (`GetTickCount64`, about 16 ms steps) is precise enough for stretches counted in hundreds of
//! milliseconds.
//!
//! Marks don't nest: work started inside other work (a message dispatched by a modal loop that a
//! handler runs) replaces the mark, and its end marks the thread idle. That is what a stall is
//! about: while a modal loop pumps messages, the thread is answering. Work the outer handler does
//! after its loop returns is not seen. Windows' modal drag loop, which can go a long time without
//! dispatching anything here, marks the thread idle as it starts (`begin_modal_drag`).

use std::panic::Location;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering, fence};
use std::time::Duration;

use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    FlushProcessWriteBuffers, INFINITE, WaitOnAddress, WakeByAddressSingle,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{
    WM_GPUI_CLOSE_ONE_WINDOW, WM_GPUI_CURSOR_STYLE_CHANGED, WM_GPUI_DISPLAYS_CHANGED,
    WM_GPUI_DOCK_MENU_ACTION, WM_GPUI_FORCE_UPDATE_WINDOW, WM_GPUI_GPU_DEVICE_LOST,
    WM_GPUI_KEYBOARD_LAYOUT_CHANGED, WM_GPUI_RELEASE_GPU, WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD,
};

/// `STATE` while the UI thread is changing the mark; never a real state.
const CHANGING: u64 = u64::MAX;

/// The mark: the tick count (ms) the current state began at, shifted left by one, with the low
/// bit set while busy. Written only by the UI thread.
static STATE: AtomicU64 = AtomicU64::new(0);

/// What the busy UI thread is doing, as [`message`], [`task`] or [`event`] stored it (see
/// [`decode`]); left as it was while idle.
static WORK: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

/// Set while the reading thread waits in [`wait_for_busy`] for the UI thread to become busy; the
/// UI thread then wakes it as it marks itself busy.
static READER_PARKED: AtomicBool = AtomicBool::new(false);

/// A piece of work on the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiWork {
    /// A window message (or a key press the message loop translates), by number; see
    /// [`message_name`].
    Message(u32),
    /// A foreground task, by where it was spawned.
    Task(&'static Location<'static>),
    /// Something else Windows calls the UI thread for, such as OLE asking a window's drop target
    /// about a drag from another program, or a step of closing a window.
    Event(&'static str),
}

/// OLE's calls to a window's drop target during a drag from another program
/// (`WindowsDragDropHandler`), for [`event`].
pub(crate) static DRAG_ENTER: &str = "OLE DragEnter";
pub(crate) static DRAG_OVER: &str = "OLE DragOver";
pub(crate) static DRAG_LEAVE: &str = "OLE DragLeave";
pub(crate) static DROP: &str = "OLE Drop";

/// The steps of closing a window (`close_steps.rs`), for [`event`]: each is its own work, so the
/// stall log names the one that never returns (#1409).
pub(crate) static CLOSE_DROP_TARGET: &str = "window close: drop target";
pub(crate) static CLOSE_OWNER: &str = "window close: owner enabled again";
pub(crate) static CLOSE_HANDLERS: &str = "window close: the app's close handlers";
pub(crate) static CLOSE_ACCESSIBILITY: &str = "window close: accessibility";
pub(crate) static CLOSE_DIRECT_MANIPULATION: &str = "window close: Direct Manipulation";
pub(crate) static CLOSE_RENDERER: &str = "window close: renderer";
pub(crate) static CLOSE_DESTROY_WINDOW: &str = "window close: DestroyWindow";
pub(crate) static CLOSE_REST: &str = "window close: the rest of its state";

/// The UI thread's mark as read at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiActivity {
    /// The tick count (ms since the system started) when this was read.
    pub now_ms: u64,
    /// The tick count when the UI thread became busy with `work`, or idle.
    pub since_ms: u64,
    /// What the UI thread is busy with; `None` while it waits for messages.
    pub work: Option<UiWork>,
}

/// The UI thread's mark, from any thread. `None` when the UI thread was changing it right then;
/// ask again later.
pub fn ui_activity() -> Option<UiActivity> {
    let first = STATE.load(Ordering::Acquire);
    if first == CHANGING {
        return None;
    }
    let work = WORK.load(Ordering::Relaxed);
    // Pairs with the release fence in `begin`: a `WORK` written after `first` was replaced makes
    // the second read see the change.
    fence(Ordering::Acquire);
    if STATE.load(Ordering::Relaxed) != first {
        return None;
    }
    let busy = first & 1 == 1;
    Some(UiActivity {
        now_ms: tick_ms(),
        since_ms: first >> 1,
        work: if busy { decode(work) } else { None },
    })
}

/// Blocks the calling thread until the UI thread is busy, or `timeout` has passed (without one,
/// as long as it takes); returns at once when it is busy now. For the thread that reads the mark
/// ([`ui_activity`]): while the UI thread idles, that thread needn't wake at all.
///
/// The UI thread pays for this only while a reader waits: a load of one flag per piece of work, and
/// a wake-up call to the system for the first piece of work after the reader began to wait. The
/// reader pays for the ordering instead: `READER_PARKED` is published, and
/// `FlushProcessWriteBuffers` makes every processor's pending stores (the UI thread's mark, were
/// it just written) visible, before the mark is read once more. So either the reader sees the UI
/// thread busy and doesn't wait, or the UI thread sees the flag and wakes it; the mark's writes
/// need no fence of their own for this.
pub fn wait_for_busy(timeout: Option<Duration>) {
    let busy = |state: u64| state == CHANGING || state & 1 == 1;
    let seen = STATE.load(Ordering::Acquire);
    if busy(seen) {
        return;
    }
    READER_PARKED.store(true, Ordering::SeqCst);
    // SAFETY: takes no arguments.
    unsafe { FlushProcessWriteBuffers() };
    if STATE.load(Ordering::SeqCst) == seen {
        // The mark is compared with `seen` by the system, atomically with going to sleep, so a
        // change after the check above wakes the wait at once or doesn't let it begin.
        // `None` would mean no wait at all for this binding; forever is `INFINITE`.
        let milliseconds = timeout.map_or(INFINITE, |timeout| {
            u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1)
        });
        // SAFETY: both pointers are to eight bytes that stay valid for the call (`STATE` is a
        // static, `seen` is a local), and the size says so.
        let _ = unsafe {
            WaitOnAddress(
                ptr::from_ref(&STATE).cast(),
                ptr::from_ref(&seen).cast(),
                size_of::<u64>(),
                Some(milliseconds),
            )
        };
    }
    READER_PARKED.store(false, Ordering::Relaxed);
}

/// The name of window message `message` as Windows' headers spell it (GPUI's own messages by
/// what they do), for the messages GPUI's windows handle and a few common others. `None` for the
/// rest.
pub fn message_name(message: u32) -> Option<&'static str> {
    Some(match message {
        WM_NCCREATE => "WM_NCCREATE",
        WM_CREATE => "WM_CREATE",
        WM_DESTROY => "WM_DESTROY",
        WM_NCDESTROY => "WM_NCDESTROY",
        WM_CLOSE => "WM_CLOSE",
        WM_ACTIVATE => "WM_ACTIVATE",
        WM_NCACTIVATE => "WM_NCACTIVATE",
        WM_MOUSEACTIVATE => "WM_MOUSEACTIVATE",
        WM_SETFOCUS => "WM_SETFOCUS",
        WM_KILLFOCUS => "WM_KILLFOCUS",
        WM_SHOWWINDOW => "WM_SHOWWINDOW",
        WM_MOVE => "WM_MOVE",
        WM_SIZE => "WM_SIZE",
        WM_WINDOWPOSCHANGING => "WM_WINDOWPOSCHANGING",
        WM_WINDOWPOSCHANGED => "WM_WINDOWPOSCHANGED",
        WM_GETMINMAXINFO => "WM_GETMINMAXINFO",
        WM_ENTERSIZEMOVE => "WM_ENTERSIZEMOVE",
        WM_EXITSIZEMOVE => "WM_EXITSIZEMOVE",
        WM_ENTERMENULOOP => "WM_ENTERMENULOOP",
        WM_EXITMENULOOP => "WM_EXITMENULOOP",
        WM_ENTERIDLE => "WM_ENTERIDLE",
        WM_SYSCOMMAND => "WM_SYSCOMMAND",
        WM_TIMER => "WM_TIMER",
        WM_NCCALCSIZE => "WM_NCCALCSIZE",
        WM_DPICHANGED => "WM_DPICHANGED",
        WM_DISPLAYCHANGE => "WM_DISPLAYCHANGE",
        WM_NCHITTEST => "WM_NCHITTEST",
        WM_ERASEBKGND => "WM_ERASEBKGND",
        WM_PAINT => "WM_PAINT (frame)",
        WM_MOUSEMOVE => "WM_MOUSEMOVE",
        WM_MOUSELEAVE => "WM_MOUSELEAVE",
        WM_NCMOUSELEAVE => "WM_NCMOUSELEAVE",
        WM_NCMOUSEMOVE => "WM_NCMOUSEMOVE",
        WM_NCLBUTTONDOWN => "WM_NCLBUTTONDOWN",
        WM_NCLBUTTONDBLCLK => "WM_NCLBUTTONDBLCLK",
        WM_NCLBUTTONUP => "WM_NCLBUTTONUP",
        WM_NCRBUTTONDOWN => "WM_NCRBUTTONDOWN",
        WM_NCRBUTTONUP => "WM_NCRBUTTONUP",
        WM_NCMBUTTONDOWN => "WM_NCMBUTTONDOWN",
        WM_NCMBUTTONUP => "WM_NCMBUTTONUP",
        WM_LBUTTONDOWN => "WM_LBUTTONDOWN",
        WM_LBUTTONDBLCLK => "WM_LBUTTONDBLCLK",
        WM_LBUTTONUP => "WM_LBUTTONUP",
        WM_RBUTTONDOWN => "WM_RBUTTONDOWN",
        WM_RBUTTONUP => "WM_RBUTTONUP",
        WM_MBUTTONDOWN => "WM_MBUTTONDOWN",
        WM_MBUTTONUP => "WM_MBUTTONUP",
        WM_XBUTTONDOWN => "WM_XBUTTONDOWN",
        WM_XBUTTONUP => "WM_XBUTTONUP",
        WM_XBUTTONDBLCLK => "WM_XBUTTONDBLCLK",
        WM_CAPTURECHANGED => "WM_CAPTURECHANGED",
        WM_MOUSEWHEEL => "WM_MOUSEWHEEL",
        WM_MOUSEHWHEEL => "WM_MOUSEHWHEEL",
        WM_POINTERDOWN => "WM_POINTERDOWN",
        WM_POINTERUPDATE => "WM_POINTERUPDATE",
        WM_POINTERUP => "WM_POINTERUP",
        WM_POINTERCAPTURECHANGED => "WM_POINTERCAPTURECHANGED",
        WM_POINTERACTIVATE => "WM_POINTERACTIVATE",
        DM_POINTERHITTEST => "DM_POINTERHITTEST",
        WM_KEYDOWN => "WM_KEYDOWN",
        WM_KEYUP => "WM_KEYUP",
        WM_SYSKEYDOWN => "WM_SYSKEYDOWN",
        WM_SYSKEYUP => "WM_SYSKEYUP",
        WM_CHAR => "WM_CHAR",
        WM_PASTE => "WM_PASTE",
        // `WM_APPCOMMAND` (see `handle_appcommand_msg`).
        0x0319 => "WM_APPCOMMAND",
        WM_IME_STARTCOMPOSITION => "WM_IME_STARTCOMPOSITION",
        WM_IME_COMPOSITION => "WM_IME_COMPOSITION",
        WM_SETCURSOR => "WM_SETCURSOR",
        WM_SETTINGCHANGE => "WM_SETTINGCHANGE",
        WM_INPUTLANGCHANGE => "WM_INPUTLANGCHANGE",
        WM_GETOBJECT => "WM_GETOBJECT",
        WM_COPYDATA => "WM_COPYDATA",
        WM_POWERBROADCAST => "WM_POWERBROADCAST",
        WM_WTSSESSION_CHANGE => "WM_WTSSESSION_CHANGE",
        WM_QUERYENDSESSION => "WM_QUERYENDSESSION",
        WM_ENDSESSION => "WM_ENDSESSION",
        WM_GPUI_CURSOR_STYLE_CHANGED => "GPUI cursor change",
        WM_GPUI_CLOSE_ONE_WINDOW => "GPUI window closing",
        WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD => "GPUI foreground tasks",
        WM_GPUI_DOCK_MENU_ACTION => "GPUI jump list action",
        WM_GPUI_FORCE_UPDATE_WINDOW => "GPUI forced frame",
        WM_GPUI_KEYBOARD_LAYOUT_CHANGED => "GPUI keyboard layout change",
        WM_GPUI_GPU_DEVICE_LOST => "GPUI GPU device lost",
        WM_GPUI_DISPLAYS_CHANGED => "GPUI displays change",
        WM_GPUI_RELEASE_GPU => "GPUI GPU release check",
        _ => return None,
    })
}

/// Marks the UI thread busy with window message `message` until the guard is dropped. UI thread
/// only.
#[inline]
pub(crate) fn message(message: u32) -> Busy {
    begin(encode_message(message))
}

/// Marks the UI thread busy with the foreground task spawned at `location` until the guard is
/// dropped. UI thread only.
#[inline]
pub(crate) fn task(location: &'static Location<'static>) -> Busy {
    begin(ptr::from_ref(location).cast_mut().cast())
}

/// Marks the UI thread busy with `name` (one of the statics above) until the guard is dropped.
/// UI thread only.
#[inline]
pub(crate) fn event(name: &'static &'static str) -> Busy {
    begin(
        ptr::from_ref(name)
            .cast_mut()
            .cast::<()>()
            .map_addr(|addr| addr | EVENT_TAG),
    )
}

/// Marks the UI thread idle now: it waits in a loop that dispatches what comes (Windows' modal
/// drag loop). UI thread only.
#[inline]
pub(crate) fn idle() {
    STATE.store(tick_ms() << 1, Ordering::Release);
}

/// Marks the UI thread idle when dropped (see [`message`], [`task`]).
#[must_use]
pub(crate) struct Busy(());

impl Drop for Busy {
    #[inline]
    fn drop(&mut self) {
        idle();
    }
}

/// A seqlock with a single writer: `STATE` says "changing" while `WORK` is replaced, so a reader
/// never pairs one piece of work with another's start.
#[inline]
fn begin(work: *mut ()) -> Busy {
    STATE.store(CHANGING, Ordering::Relaxed);
    fence(Ordering::Release);
    WORK.store(work, Ordering::Relaxed);
    STATE.store((tick_ms() << 1) | 1, Ordering::Release);
    // A reader waiting for the UI thread to become busy (`wait_for_busy`) is woken; the flag is
    // only set while one waits, so this is a load of one flag the rest of the time.
    if READER_PARKED.load(Ordering::Relaxed) {
        // SAFETY: the address is only compared and used to find the waiters; `STATE` is a static.
        unsafe { WakeByAddressSingle(ptr::from_ref(&STATE).cast()) };
    }
    Busy(())
}

/// The low two bits of `WORK` say what it holds: a `Location` and a `&str` are at least
/// 4-aligned, so their addresses end in `00`; an event's is tagged `10`, and a message is an odd
/// value that points nowhere.
const TAG_MASK: usize = 0b11;
const EVENT_TAG: usize = 0b10;

/// `message` as a `WORK` value: odd, so it is no address.
fn encode_message(message: u32) -> *mut () {
    ptr::without_provenance_mut(((message as usize) << 1) | 1)
}

fn decode(work: *mut ()) -> Option<UiWork> {
    if work.is_null() {
        return None;
    }
    let tag = work.addr() & TAG_MASK;
    if tag & 1 == 1 {
        return Some(UiWork::Message((work.addr() >> 1) as u32));
    }
    if tag == EVENT_TAG {
        let name = work
            .map_addr(|addr| addr & !TAG_MASK)
            .cast::<&'static str>();
        // SAFETY: a `WORK` tagged as an event is only ever stored by `event`, from a
        // `&'static &'static str`, which stays valid for the whole program.
        return Some(UiWork::Event(unsafe { *name }));
    }
    let location = work.cast::<Location<'static>>();
    // SAFETY: any other non-null `WORK` is only ever stored by `task`, from a
    // `&'static Location<'static>`, which stays valid for the whole program.
    Some(UiWork::Task(unsafe { &*location }))
}

/// Milliseconds since the system started.
#[inline]
fn tick_ms() -> u64 {
    // SAFETY: takes no arguments and only reads the tick count the system keeps in memory shared
    // with every process.
    unsafe { GetTickCount64() }
}
