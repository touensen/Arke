//! Arke: lets the vsync thread sleep while no window needs frames (see third_party/README.md).
//!
//! Upstream, the `VSyncProvider` thread invalidates every window on every vblank, so an idle app
//! wakes its UI thread at about twice the refresh rate, minimized or with no window at all. GPUI's
//! core already supports frame sources that stop for idle windows: it calls the window's frame
//! waker (and `schedule_frame`) whenever it needs a frame. This is the Windows side of that,
//! modeled on the macOS display link:
//!
//! - A window goes idle after a vsync tick in which GPUI neither presented nor asked for another
//!   frame. The vsync thread skips idle, hidden and minimized windows.
//! - When no window is left to tick, the vsync thread waits on [`VSyncWake`] (or on the device's
//!   removed event) instead of `DwmFlush`.
//! - Any frame demand ([`WindowFrames::wake`]) marks the window busy again and wakes the thread.
//! - A window whose swap chain still holds its last frame ([`FrameLatency`]) is not ticked until
//!   the swap chain has room; when nothing else ticks, the thread sleeps on that too.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context as _, Result};
use gpui_util::ResultExt as _;
use parking_lot::Mutex;
use smallvec::SmallVec;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Graphics::Direct3D11::{ID3D11Device, ID3D11Device4},
        System::{
            SystemServices::MAXIMUM_WAIT_OBJECTS,
            Threading::{
                CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
                WaitForSingleObject,
            },
        },
    },
    core::Interface as _,
};

/// An auto-reset event the vsync thread sleeps on while every window is idle. One per platform,
/// shared with each window; it outlives vsync threads, which come and go with the GPU.
pub(crate) struct VSyncWake {
    event: HANDLE,
}

// SAFETY: an event handle may be signaled and waited on from any thread.
unsafe impl Send for VSyncWake {}
unsafe impl Sync for VSyncWake {}

impl VSyncWake {
    pub(crate) fn new() -> Result<Arc<Self>> {
        let event = unsafe { CreateEventW(None, false, false, None) }.context("CreateEventW")?;
        Ok(Arc::new(Self { event }))
    }

    /// Wakes the vsync thread if it is waiting, or makes its next wait return at once.
    pub(crate) fn notify(&self) {
        unsafe { SetEvent(self.event) }.log_err();
    }

    /// Clears a pending wake. The vsync thread calls this before it looks at the windows, so a
    /// wake that comes after the look still ends the wait that follows.
    pub(crate) fn reset(&self) {
        unsafe { ResetEvent(self.event) }.log_err();
    }

    /// Sleeps until [`Self::notify`], until `device_removed` (if any) is signaled, or until one of
    /// the `full` swap chains has room for a frame. In the last case that swap chain's
    /// [`FrameLatency`] holds the room, so its window can be ticked at once.
    pub(crate) fn wait(
        &self,
        device_removed: Option<&DeviceRemovedEvent>,
        full: &[FullSwapChain],
    ) -> WakeReason {
        let mut handles: SmallVec<[HANDLE; 6]> = SmallVec::new();
        handles.push(self.event);
        handles.extend(device_removed.map(|d| d.event));
        let first_swap_chain = handles.len();
        // A window or two waits here at a time; more than the system's limit just wait for the
        // next tick.
        let room = (MAXIMUM_WAIT_OBJECTS as usize).saturating_sub(first_swap_chain);
        handles.extend(full.iter().take(room).map(|swap_chain| swap_chain.object.0));
        let result = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        match result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize {
            0 => WakeReason::Notified,
            index if index < first_swap_chain => WakeReason::DeviceRemoved,
            index if index < handles.len() => {
                // The wait took the swap chain's room; its window draws next.
                full[index - first_swap_chain].latency.took();
                WakeReason::SwapChainRoom
            }
            // A failed wait: look at the windows again.
            _ => WakeReason::Notified,
        }
    }
}

impl Drop for VSyncWake {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.event) }.log_err();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WakeReason {
    Notified,
    DeviceRemoved,
    /// A swap chain that was full has room for a frame: its window draws now, without waiting
    /// for the next vblank, as the swap chain itself paced it.
    SwapChainRoom,
}

/// A swap chain's frame latency waitable object (`IDXGISwapChain2::GetFrameLatencyWaitableObject`):
/// signaled when the swap chain can take another frame without queueing it behind one that is
/// not shown yet. The handle is the app's to close. Holding it keeps the object alive after the
/// swap chain is gone, so a wait on it never outlives its handle; it just isn't signaled again.
pub(crate) struct LatencyObject(HANDLE);

// SAFETY: a waitable handle may be waited on and closed from any thread.
unsafe impl Send for LatencyObject {}
unsafe impl Sync for LatencyObject {}

impl LatencyObject {
    pub(crate) fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    /// Takes the room for one frame if there is some, without waiting.
    fn try_take(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) }.0 == WAIT_OBJECT_0.0
    }
}

impl Drop for LatencyObject {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) }.log_err();
    }
}

/// Arke: whether a window's swap chain has room for the next frame, shared by its renderer (UI
/// thread) and the vsync thread. With a maximum frame latency of one, a frame drawn while the last
/// one is still queued would wait behind it, and so would the input it shows; the vsync thread
/// ticks such a window once the swap chain has room instead, which drops a frame when the GPU
/// falls behind rather than adding a frame of delay.
///
/// The object is a semaphore: each wait that returns takes one frame's room, and the swap chain
/// gives it back as a presented frame is shown. So the room taken is held (`has_room`) until a frame
/// is presented, however many ticks the window takes to present one; waiting again before that
/// would take room no frame gives back.
pub(crate) struct FrameLatency {
    /// The current swap chain's object, replaced with the swap chain. `None` without one: the
    /// legacy swap chain (`ARKE_SWAP_CHAIN_LEGACY`), or none could be had, and frames are not held.
    object: Mutex<Option<Arc<LatencyObject>>>,
    /// Room was taken and no frame presented since.
    has_room: AtomicBool,
}

impl FrameLatency {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            object: Mutex::new(None),
            has_room: AtomicBool::new(false),
        })
    }

    /// The renderer made a new swap chain (or dropped it, with `None`).
    pub(crate) fn replace(&self, object: Option<LatencyObject>) {
        *self.object.lock() = object.map(Arc::new);
        self.has_room.store(false, Ordering::Release);
    }

    /// The renderer presented a frame, which used the room.
    pub(crate) fn presented(&self) {
        self.has_room.store(false, Ordering::Release);
    }

    /// Whether a frame drawn now goes straight to the screen at the next composition; takes the
    /// room if there is some. Otherwise gives the object to wait on.
    pub(crate) fn room(&self) -> std::result::Result<(), Arc<LatencyObject>> {
        if self.has_room.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(object) = self.object.lock().clone() else {
            return Ok(());
        };
        if object.try_take() {
            self.took();
            Ok(())
        } else {
            Err(object)
        }
    }

    fn took(&self) {
        self.has_room.store(true, Ordering::Release);
    }
}

/// A swap chain the vsync thread found full, to sleep on along with its wake.
pub(crate) struct FullSwapChain {
    latency: Arc<FrameLatency>,
    object: Arc<LatencyObject>,
}

impl FullSwapChain {
    pub(crate) fn new(latency: Arc<FrameLatency>, object: Arc<LatencyObject>) -> Self {
        Self { latency, object }
    }
}

/// Signaled by the driver when a D3D11 device is removed, so a sleeping vsync thread still
/// notices a lost device (it checks for that only when it runs).
pub(crate) struct DeviceRemovedEvent {
    device: ID3D11Device4,
    event: HANDLE,
    cookie: u32,
}

impl DeviceRemovedEvent {
    /// `None` when the driver doesn't support it (before Windows 10 1703): the vsync thread then
    /// notices device loss on its next frame, as upstream does.
    pub(crate) fn register(device: &ID3D11Device) -> Option<Self> {
        let device = device.cast::<ID3D11Device4>().ok()?;
        let event = unsafe { CreateEventW(None, false, false, None) }.log_err()?;
        match unsafe { device.RegisterDeviceRemovedEvent(event) } {
            Ok(cookie) => Some(Self {
                device,
                event,
                cookie,
            }),
            Err(error) => {
                log::warn!("RegisterDeviceRemovedEvent: {error}");
                unsafe { CloseHandle(event) }.log_err();
                None
            }
        }
    }
}

impl Drop for DeviceRemovedEvent {
    fn drop(&mut self) {
        unsafe {
            self.device.UnregisterDeviceRemoved(self.cookie);
            CloseHandle(self.event).log_err();
        }
    }
}

/// One window's frame demand, written on the UI thread and read by the vsync thread.
pub(crate) struct WindowFrames {
    /// Nothing asked for a frame during the last tick: the vsync thread leaves the window alone.
    idle: AtomicBool,
    /// GPUI asked for a frame, or the window presented, since the current tick began.
    woken: AtomicBool,
    vsync: Arc<VSyncWake>,
}

impl WindowFrames {
    /// A new window starts busy, so its first frames are drawn.
    pub(crate) fn new(vsync: Arc<VSyncWake>) -> Self {
        Self {
            idle: AtomicBool::new(false),
            woken: AtomicBool::new(false),
            vsync,
        }
    }

    /// Frame demand: keep (or start) ticking this window.
    pub(crate) fn wake(&self) {
        self.woken.store(true, Ordering::Relaxed);
        self.idle.store(false, Ordering::Release);
        self.vsync.notify();
    }

    /// Called before GPUI handles a frame request.
    pub(crate) fn begin_frame(&self) {
        self.woken.store(false, Ordering::Relaxed);
    }

    /// Called after GPUI handled a frame request: goes idle unless GPUI presented or asked for
    /// another frame meanwhile. Returns whether it went idle.
    pub(crate) fn end_frame(&self) -> bool {
        let idle = !self.woken.load(Ordering::Relaxed);
        if idle {
            self.idle.store(true, Ordering::Release);
        }
        idle
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.idle.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn frames() -> WindowFrames {
        WindowFrames::new(VSyncWake::new().unwrap())
    }

    #[test]
    fn a_new_window_ticks_until_a_frame_without_demand() {
        let frames = frames();
        assert!(!frames.is_idle());
        frames.begin_frame();
        assert!(frames.end_frame());
        assert!(frames.is_idle());
    }

    #[test]
    fn presenting_or_asking_for_a_frame_keeps_the_window_ticking() {
        let frames = frames();
        frames.begin_frame();
        frames.wake();
        assert!(!frames.end_frame());
        assert!(!frames.is_idle());
        // The tick after that has no demand: idle.
        frames.begin_frame();
        assert!(frames.end_frame());
    }

    #[test]
    fn demand_between_ticks_wakes_an_idle_window() {
        let frames = frames();
        frames.begin_frame();
        frames.end_frame();
        assert!(frames.is_idle());
        frames.wake();
        assert!(!frames.is_idle());
    }

    #[test]
    fn a_wake_after_reset_ends_the_wait() {
        let vsync = VSyncWake::new().unwrap();
        vsync.notify();
        vsync.reset();
        let frames = WindowFrames::new(vsync.clone());
        let waiter = std::thread::spawn({
            let vsync = vsync.clone();
            move || {
                let started = Instant::now();
                (vsync.wait(None, &[]), started.elapsed())
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        frames.wake();
        let (reason, waited) = waiter.join().unwrap();
        assert_eq!(reason, WakeReason::Notified);
        assert!(waited >= Duration::from_millis(40), "{waited:?}");
    }

    #[test]
    fn a_wake_before_the_wait_is_not_lost() {
        let vsync = VSyncWake::new().unwrap();
        vsync.reset();
        vsync.notify();
        assert_eq!(vsync.wait(None, &[]), WakeReason::Notified);
    }

    /// A stand-in for a swap chain's frame latency object: a semaphore with room for one frame,
    /// and a way to give the room back as the swap chain does when a frame is shown.
    fn latency_object(room: bool) -> (LatencyObject, impl Fn()) {
        use windows::Win32::System::Threading::{CreateSemaphoreW, ReleaseSemaphore};
        let semaphore = unsafe { CreateSemaphoreW(None, room as i32, 1, None) }.unwrap();
        let shown = move || unsafe { ReleaseSemaphore(semaphore, 1, None) }.unwrap();
        (LatencyObject::new(semaphore), shown)
    }

    #[test]
    fn without_a_latency_object_a_window_always_has_room() {
        let latency = FrameLatency::new();
        assert!(latency.room().is_ok());
        latency.presented();
        assert!(latency.room().is_ok());
    }

    #[test]
    fn room_is_held_until_a_frame_is_presented() {
        let latency = FrameLatency::new();
        let (object, shown) = latency_object(true);
        latency.replace(Some(object));
        assert!(latency.room().is_ok());
        // Ticks without a present keep the room they took instead of taking more.
        assert!(latency.room().is_ok());
        latency.presented();
        // The presented frame isn't shown yet: no room.
        assert!(latency.room().is_err());
        shown();
        assert!(latency.room().is_ok());
    }

    #[test]
    fn a_new_swap_chain_starts_without_held_room() {
        let latency = FrameLatency::new();
        let (object, _shown) = latency_object(true);
        latency.replace(Some(object));
        assert!(latency.room().is_ok());
        let (full, _shown) = latency_object(false);
        latency.replace(Some(full));
        assert!(latency.room().is_err());
    }

    #[test]
    fn a_full_swap_chain_wakes_the_vsync_thread_once_it_has_room() {
        let vsync = VSyncWake::new().unwrap();
        vsync.reset();
        let latency = FrameLatency::new();
        let (object, shown) = latency_object(false);
        latency.replace(Some(object));
        let Err(object) = latency.room() else {
            panic!("the swap chain should be full");
        };
        let full = [FullSwapChain::new(latency.clone(), object)];
        let waiter = std::thread::spawn({
            let vsync = vsync.clone();
            move || vsync.wait(None, &full)
        });
        shown();
        assert_eq!(waiter.join().unwrap(), WakeReason::SwapChainRoom);
        // The wait took the room for the window: it is held, not taken again.
        assert!(latency.room().is_ok());
        latency.presented();
        assert!(latency.room().is_err());
    }
}
