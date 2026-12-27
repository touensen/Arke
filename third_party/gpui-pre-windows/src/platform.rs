use std::{
    cell::{Cell, RefCell},
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering},
    },
    // Arke: for letting the GPU devices go with no window (`GpuWanted`).
    time::Instant,
};

use anyhow::{Context as _, Result, anyhow};
use futures::channel::oneshot::Receiver;
use gpui_util::{ResultExt, get_powershell, new_std_command};
use itertools::Itertools;
use parking_lot::RwLock;
use smallvec::SmallVec;
use windows::{
    UI::ViewManagement::UISettings,
    Win32::{
        Foundation::*,
        Graphics::{Direct3D11::ID3D11Device, Gdi::*},
        Security::Credentials::*,
        System::{
            Com::*,
            LibraryLoader::*,
            Ole::*,
            Power::*,
            // Arke: the session's lock state, for letting the GPU go while the user is away.
            RemoteDesktop::{
                NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
            SystemInformation::*,
            // Arke: `GUID_CONSOLE_DISPLAY_STATE` for the same.
            SystemServices::{
                GUID_CONSOLE_DISPLAY_STATE, GUID_POWER_SAVING_STATUS, POWER_REQUEST_CONTEXT_VERSION,
            },
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

use crate::*;
use gpui::*;

struct TrackedWindow {
    handle: SafeHwnd,
    frame_signal: Arc<PlatformFrameSignal>,
    /// Arke: whether the window needs vsync ticks (see `frame_gate.rs`).
    frames: Arc<WindowFrames>,
    /// Arke: whether its swap chain has room for a frame (see `SwapChainMode`).
    frame_latency: Arc<FrameLatency>,
}

impl TrackedWindow {
    fn as_raw(&self) -> HWND {
        self.handle.as_raw()
    }
}

pub struct WindowsPlatform {
    inner: Rc<WindowsPlatformInner>,
    raw_window_handles: Arc<RwLock<SmallVec<[TrackedWindow; 4]>>>,
    /// The windowing mode to start in, applied when `run` starts. Windowed when unset.
    initial_windowing: RefCell<Option<WindowingRequest>>,
    /// Arke: wakes the `VSyncProvider` thread when it sleeps because no window needs frames. Each
    /// thread gets one of its own (`begin_vsync_thread`).
    vsync_wake: RefCell<Arc<VSyncWake>>,
    // The below members will never change throughout the entire lifecycle of the app.
    /// Created with `headless()`: never windowed, and without a real text system.
    headless: bool,
    icon: HICON,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    drop_target_helper: Option<IDropTargetHelper>,
    /// Flag to instruct the `VSyncProvider` thread to invalidate the directx devices
    /// as resizing them has failed, causing us to have lost at least the render target.
    invalidate_devices: Arc<AtomicBool>,
    handle: HWND,
    suspend_resume_notification: RefCell<Option<HPOWERNOTIFY>>,
    power_saving_notification: RefCell<Option<HPOWERNOTIFY>>,
    disable_direct_composition: bool,
    has_package_identity: bool,
    app_identity: RefCell<Option<(String, String)>>,
    system_notifications: RefCell<SystemNotificationState>,
}

struct WindowsPlatformInner {
    state: WindowsPlatformState,
    raw_window_handles: std::sync::Weak<RwLock<SmallVec<[TrackedWindow; 4]>>>,
    // The below members will never change throughout the entire lifecycle of the app.
    validation_number: usize,
    main_receiver: PriorityQueueReceiver<RunnableVariant>,
    dispatcher: Arc<WindowsDispatcher>,
}

pub(crate) struct WindowsPlatformState {
    callbacks: PlatformCallbacks,
    menus: RefCell<Vec<OwnedMenu>>,
    jump_list: RefCell<JumpList>,
    // NOTE: standard cursor handles don't need to close.
    pub(crate) current_cursor: Cell<Option<HCURSOR>>,
    /// Shared with each window so `WM_SETCURSOR` can read it directly.
    pub(crate) cursor_visible: Arc<AtomicBool>,
    /// Shared with each window to coordinate draws across windows on the UI
    /// thread; see [`DrawCoordinator`].
    pub(crate) draw_coordinator: Rc<DrawCoordinator>,
    directx_devices: RefCell<Option<DirectXDevices>>,
    /// Arke: the DirectX devices, made on another thread from `new` on when the platform will
    /// likely be windowed (see `PendingDevices`). Taken by `attach_gpu`, or dropped by
    /// `connect_initially` if the platform starts headless after all.
    pending_devices: RefCell<Option<PendingDevices>>,
    /// Arke: windowed, but the devices are left to `finish_attach`, which the next window calls:
    /// `run` connected while they were still being made, or they were let go while no window was
    /// open (`release_gpu_if_idle`).
    attach_pending: Cell<bool>,
    /// Stops the current `VSyncProvider` thread, which runs while the devices are attached.
    vsync_stop: RefCell<Option<VSyncStop>>,
    /// Arke: what the closed windows left on the GPU was given back since the last window opened
    /// (see `release_gpu_if_idle`).
    gpu_memory_released: Cell<bool>,
    /// Arke: whether the user is away, as the session, the display and sleep last said.
    presence: Cell<Presence>,
    /// Arke: the session and display notifications `presence` follows are registered (see
    /// `watch_presence`); the display one, to unregister.
    presence_watched: Cell<bool>,
    display_notification: RefCell<Option<HPOWERNOTIFY>>,
    low_power_mode_enabled: Cell<bool>,
}

/// Arke: what says the user is away from the computer, for letting the GPU go
/// (`release_gpu_if_idle`). Away while any of them holds.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Presence {
    /// The session is locked (`WTS_SESSION_LOCK`).
    locked: bool,
    /// The display is off (`GUID_CONSOLE_DISPLAY_STATE` 0). Dimmed counts as on: the display dims
    /// shortly before it turns off, and the user is often still there and moves the mouse.
    display_off: bool,
    /// The system is going to sleep (`PBT_APMSUSPEND`), until it resumes.
    asleep: bool,
}

impl Presence {
    /// Why the user counts as away, or `None` while they are present.
    fn away(self) -> Option<&'static str> {
        if self.asleep {
            Some("the system is going to sleep")
        } else if self.locked {
            Some("the session is locked")
        } else if self.display_off {
            Some("the display is off")
        } else {
            None
        }
    }
}

#[derive(Default)]
struct PlatformCallbacks {
    open_urls: Cell<Option<Box<dyn FnMut(Vec<String>)>>>,
    quit: Cell<Option<Box<dyn FnMut() -> bool>>>,
    reopen: Cell<Option<Box<dyn FnMut()>>>,
    app_menu_action: Cell<Option<Box<dyn FnMut(&dyn Action)>>>,
    will_open_app_menu: Cell<Option<Box<dyn FnMut()>>>,
    validate_app_menu_command: Cell<Option<Box<dyn FnMut(&dyn Action) -> bool>>>,
    keyboard_layout_change: Cell<Option<Box<dyn FnMut()>>>,
    system_sleep: Cell<Option<Box<dyn FnMut()>>>,
    system_wake: Cell<Option<Box<dyn FnMut()>>>,
    low_power_mode_change: Cell<Option<Box<dyn FnMut()>>>,
    displays_changed: Cell<Option<Box<dyn FnMut()>>>,
}

impl WindowsPlatformState {
    fn new(directx_devices: Option<DirectXDevices>) -> Self {
        let callbacks = PlatformCallbacks::default();
        let jump_list = JumpList::new();
        let current_cursor = load_cursor(CursorStyle::Arrow);

        Self {
            callbacks,
            jump_list: RefCell::new(jump_list),
            current_cursor: Cell::new(current_cursor),
            cursor_visible: Arc::new(AtomicBool::new(true)),
            draw_coordinator: Rc::new(DrawCoordinator::new()),
            directx_devices: RefCell::new(directx_devices),
            pending_devices: RefCell::new(None),
            attach_pending: Cell::new(false),
            vsync_stop: RefCell::new(None),
            gpu_memory_released: Cell::new(false),
            presence: Cell::new(Presence::default()),
            presence_watched: Cell::new(false),
            display_notification: RefCell::new(None),
            low_power_mode_enabled: Cell::new(false),
            menus: RefCell::new(Vec::new()),
        }
    }

    /// Whether windows can be opened: the devices are there, still being made, or let go until
    /// the next window makes them again.
    fn is_windowed(&self) -> bool {
        // Arke: also while the devices are still being made (see `finish_attach`).
        self.attach_pending.get() || self.directx_devices.borrow().is_some()
    }

    /// Stops vsync and releases the DirectX devices. No window may be open.
    fn detach_gpu(&self) {
        // Arke: devices still being made are dropped when they arrive.
        self.attach_pending.set(false);
        self.pending_devices.borrow_mut().take();
        if let Some(stop) = self.vsync_stop.borrow_mut().take() {
            stop.signal();
        }
        self.directx_devices.borrow_mut().take();
    }
}

/// Arke: stops a `VSyncProvider` thread.
struct VSyncStop {
    stop: Arc<AtomicBool>,
    wake: Arc<VSyncWake>,
}

impl VSyncStop {
    fn signal(self) {
        // Not joined: the thread can be sending this thread a message. It exits after its next
        // vsync, and drops its reference to the devices then.
        self.stop.store(true, Ordering::Release);
        // Arke: with no window left it is asleep; wake it so it can exit.
        self.wake.notify();
    }
}

struct PowerRequest {
    handle: HANDLE,
    // `PowerCreateRequest` retains a pointer into the reason string for the
    // lifetime of the handle, so the UTF-16 buffer must outlive the request.
    _reason: Vec<u16>,
}

unsafe impl Send for PowerRequest {}

impl PowerRequest {
    fn prevent_idle_sleep(reason: &str) -> Result<Self> {
        let mut reason = reason.encode_utf16().chain([0]).collect::<Vec<_>>();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        let handle = unsafe { PowerCreateRequest(&context) }
            .context("Failed to create a Windows power request")?;
        if let Err(error) = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) } {
            unsafe { CloseHandle(handle) }
                .context("Failed to close the Windows power request")
                .log_err();
            return Err(error).context("Failed to set the Windows power request");
        }
        Ok(Self {
            handle,
            _reason: reason,
        })
    }
}

impl Drop for PowerRequest {
    fn drop(&mut self) {
        unsafe { PowerClearRequest(self.handle, PowerRequestSystemRequired) }
            .context("Failed to clear the Windows power request")
            .log_err();
        unsafe { CloseHandle(self.handle) }
            .context("Failed to close the Windows power request")
            .log_err();
    }
}

impl WindowsPlatform {
    pub fn new(headless: bool) -> Result<Self> {
        // Arke: the DirectX devices start now, on another thread, when the default windowed start
        // can show windows (what `connect_initially` checks). They are dropped unused if the app
        // asks to start headless instead.
        let pending_devices = (!headless
            && check_can_show_windows(&GraphicalEnvironment::detect()).is_ok())
        .then(PendingDevices::start);
        unsafe {
            OleInitialize(None).context("unable to initialize Windows OLE")?;
        }
        // A platform that can become windowed needs the real text system from the start: the app
        // keeps the one it's created with.
        let text_system: Arc<dyn PlatformTextSystem> = if !headless {
            Arc::new(DirectWriteTextSystem::new().context("Error creating DirectWriteTextSystem")?)
        } else {
            Arc::new(gpui::NoopTextSystem::new())
        };

        let (main_sender, main_receiver) = PriorityQueueReceiver::new();
        let validation_number = if usize::BITS == 64 {
            rand::random::<u64>() as usize
        } else {
            rand::random::<u32>() as usize
        };
        let raw_window_handles = Arc::new(RwLock::new(SmallVec::new()));

        register_platform_window_class();
        let mut context = PlatformWindowCreateContext {
            inner: None,
            raw_window_handles: Arc::downgrade(&raw_window_handles),
            validation_number,
            main_sender: Some(main_sender),
            main_receiver: Some(main_receiver),
            directx_devices: None,
            dispatcher: None,
        };
        // A hidden top-level window rather than a message-only one, since only
        // top-level windows receive system broadcasts such as `WM_DISPLAYCHANGE`
        // and `WM_ENDSESSION`, which the app needs even with no windows open.
        let result = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PLATFORM_WINDOW_CLASS_NAME,
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                Some(&raw const context as *const _),
            )
        };
        let inner = context
            .inner
            .take()
            .context("CreateWindowExW did not run correctly")??;
        *inner.state.pending_devices.borrow_mut() = pending_devices;
        let mut power_status = SYSTEM_POWER_STATUS::default();
        match unsafe { GetSystemPowerStatus(&mut power_status) } {
            Ok(()) => inner
                .state
                .low_power_mode_enabled
                .set(power_status.SystemStatusFlag == 1),
            Err(error) => log::warn!("Failed to query Windows battery saver status: {error}"),
        }
        let dispatcher = context
            .dispatcher
            .take()
            .context("CreateWindowExW did not run correctly")?;
        let handle = result?;
        // Arke: where `release_gpu_when_idle` and the last renderer post to.
        GpuWanted::platform_window_made(handle, validation_number);

        let disable_direct_composition = std::env::var(DISABLE_DIRECT_COMPOSITION)
            .is_ok_and(|value| value == "true" || value == "1");
        let background_executor = BackgroundExecutor::new(dispatcher.clone());
        let foreground_executor = ForegroundExecutor::new(dispatcher);

        let drop_target_helper: Option<IDropTargetHelper> = if !headless {
            Some(unsafe {
                CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)
                    .context("Error creating drop target helper.")?
            })
        } else {
            None
        };
        let icon = if !headless {
            load_icon().unwrap_or_default()
        } else {
            HICON::default()
        };

        Ok(Self {
            inner,
            handle,
            raw_window_handles,
            initial_windowing: RefCell::new(None),
            vsync_wake: RefCell::new(VSyncWake::new()?),
            headless,
            icon,
            background_executor,
            foreground_executor,
            text_system,
            suspend_resume_notification: RefCell::new(None),
            power_saving_notification: RefCell::new(None),
            disable_direct_composition,
            has_package_identity: has_package_identity(),
            drop_target_helper,
            invalidate_devices: Arc::new(AtomicBool::new(false)),
            app_identity: RefCell::new(None),
            system_notifications: RefCell::new(SystemNotificationState::new()),
        })
    }

    pub(crate) fn window_from_hwnd(&self, hwnd: HWND) -> Option<Rc<WindowsWindowInner>> {
        self.inner.window_from_hwnd(hwnd)
    }

    #[inline]
    fn post_message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) {
        self.raw_window_handles
            .read()
            .iter()
            .for_each(|handle| unsafe {
                PostMessageW(Some(handle.as_raw()), message, wparam, lparam).log_err();
            });
    }

    fn generate_creation_info(&self) -> WindowCreationInfo {
        WindowCreationInfo {
            icon: self.icon,
            executor: self.foreground_executor.clone(),
            current_cursor: self.inner.state.current_cursor.get(),
            cursor_visible: self.inner.state.cursor_visible.clone(),
            drop_target_helper: self.drop_target_helper.clone().unwrap(),
            validation_number: self.inner.validation_number,
            main_receiver: self.inner.main_receiver.clone(),
            platform_window_handle: self.handle,
            disable_direct_composition: self.disable_direct_composition,
            directx_devices: self.inner.state.directx_devices.borrow().clone().unwrap(),
            invalidate_devices: self.invalidate_devices.clone(),
            draw_coordinator: self.inner.state.draw_coordinator.clone(),
            vsync_wake: self.vsync_wake.borrow().clone(),
        }
    }

    fn set_dock_menus(&self, menus: Vec<MenuItem>) {
        let mut actions = Vec::new();
        menus.into_iter().for_each(|menu| {
            if let Some(dock_menu) = DockMenuItem::new(menu).log_err() {
                actions.push(dock_menu);
            }
        });
        self.inner.state.jump_list.borrow_mut().dock_menus = actions;
        let borrow = self.inner.state.jump_list.borrow();
        let dock_menus = borrow
            .dock_menus
            .iter()
            .map(|menu| (menu.name.clone(), menu.description.clone()))
            .collect::<Vec<_>>();
        let recent_workspaces = borrow.recent_workspaces.clone();
        self.background_executor
            .spawn(async move {
                update_jump_list(&recent_workspaces, &dock_menus).log_err();
            })
            .detach();
    }

    fn update_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Vec<SmallVec<[PathBuf; 2]>>,
    ) -> Task<Vec<SmallVec<[PathBuf; 2]>>> {
        let mut actions = Vec::new();
        menus.into_iter().for_each(|menu| {
            if let Some(dock_menu) = DockMenuItem::new(menu).log_err() {
                actions.push(dock_menu);
            }
        });
        let mut jump_list = self.inner.state.jump_list.borrow_mut();
        jump_list.dock_menus = actions;
        jump_list.recent_workspaces = entries.into();
        let dock_menus = jump_list
            .dock_menus
            .iter()
            .map(|menu| (menu.name.clone(), menu.description.clone()))
            .collect::<Vec<_>>();
        let recent_workspaces = jump_list.recent_workspaces.clone();
        self.background_executor.spawn(async move {
            update_jump_list(&recent_workspaces, &dock_menus)
                .log_err()
                .unwrap_or_default()
        })
    }

    fn find_current_active_window(&self) -> Option<HWND> {
        let active_window_hwnd = unsafe { GetActiveWindow() };
        if active_window_hwnd.is_invalid() {
            return None;
        }
        self.raw_window_handles
            .read()
            .iter()
            .find(|hwnd| hwnd.as_raw() == active_window_hwnd)
            .map(|hwnd| hwnd.as_raw())
    }

    fn is_windowed(&self) -> bool {
        self.inner.state.is_windowed()
    }

    /// Connects in the initial windowing mode, before the app finishes launching.
    ///
    /// # Panics
    ///
    /// Panics if DirectX can't be initialized, since the app can't start. Starts headless if this
    /// process can't show windows, for example when started over SSH.
    fn connect_initially(&self) {
        let state = &self.inner.state;
        let request = self
            .initial_windowing
            .borrow_mut()
            .take()
            .unwrap_or_else(|| WindowingRequest::Windowed(GraphicalEnvironment::detect()));
        let WindowingRequest::Windowed(environment) = request else {
            // Arke: made ahead for nothing.
            state.pending_devices.borrow_mut().take();
            return;
        };
        if let Err(error) = check_can_show_windows(&environment) {
            log::info!("starting headless: {error:#}");
            state.pending_devices.borrow_mut().take();
            return;
        }
        // Arke: devices still being made are waited for only once something needs them, so
        // `on_finish_launching` runs meanwhile.
        if state.pending_devices.borrow().is_some() {
            state.attach_pending.set(true);
            return;
        }
        self.attach_gpu()
            .unwrap_or_else(|error| panic!("failed to initialize DirectX: {error:#}"));
    }

    /// Arke: completes the windowed start `connect_initially` left to the devices being made on
    /// another thread, or makes the devices again after they were let go with no window open
    /// (`WindowsPlatformInner::release_gpu_if_idle`). Called before a window is made, and once
    /// `on_finish_launching` returns, so vsync and device-lost handling start as they did before
    /// even if no window opens.
    ///
    /// # Panics
    ///
    /// Panics if DirectX can't be initialized, as `connect_initially` did.
    fn finish_attach(&self) {
        if self.inner.state.attach_pending.replace(false) {
            self.attach_gpu()
                .unwrap_or_else(|error| panic!("failed to initialize DirectX: {error:#}"));
        }
    }

    /// Creates the DirectX devices that windows draw with, and starts vsync.
    fn attach_gpu(&self) -> Result<()> {
        // Arke: the devices made ahead on another thread, when there are any: from `new` on at
        // startup, or from `prepare_gpu` on when they were let go with no window open.
        let pending = self.inner.state.pending_devices.borrow_mut().take();
        let back = GpuWanted::window_opens();
        let waiting = Instant::now();
        let devices = match pending.or(back.ahead) {
            Some(pending) => pending.wait(),
            None => DirectXDevices::new(),
        };
        let devices = match devices {
            // Arke: made the same way as they were before they were let go, so a failure now is
            // most likely passing (a driver being updated, a GPU still waking from sleep): tried
            // again as after a device lost, rather than ending the app at its next window.
            Err(error) if back.released => {
                log::warn!("making the GPU devices again failed, trying again: {error:#}");
                try_to_recover_from_device_lost(DirectXDevices::new)
            }
            devices => devices,
        }
        .context("Creating DirectX devices")?;
        if back.released {
            let ms = |at: Instant| at.elapsed().as_secs_f64() * 1000.0;
            let ahead = match (back.returned_at, back.asked_at) {
                (Some(returned), _) => format!(
                    "made ahead as the user came back, {:.1} ms before",
                    ms(returned)
                ),
                (None, Some(asked)) => format!(
                    "made from when a window was asked for, {:.1} ms before",
                    ms(asked)
                ),
                (None, None) => "made here: nothing asked for them ahead".to_owned(),
            };
            log::info!(
                "GPU devices back for a window: the UI thread waited {:.1} ms for them, {ahead}",
                ms(waiting)
            );
            FirstFrameAfterRelease::arm(back.asked_at.unwrap_or(waiting));
        }
        *self.inner.state.directx_devices.borrow_mut() = Some(devices);
        self.begin_vsync_thread();
        Ok(())
    }

    /// Stops vsync and releases the DirectX devices. No window may be open.
    fn detach_gpu(&self) {
        self.inner.state.detach_gpu();
        // Arke: headless now, so nothing is to be made again for a window.
        GpuWanted::forget();
    }

    fn begin_vsync_thread(&self) {
        let Some(directx_devices) = self.inner.state.directx_devices.borrow().clone() else {
            return;
        };
        // Arke: a wake of its own. A thread stopped by `detach_gpu` resets and waits on its wake
        // until it sees the stop, and with the devices let go and made again for the next window
        // the two can overlap: on a shared event the old thread could take the new one's wake-up,
        // or clear it. Windows are made after this, so each gets the wake of the thread it has.
        let vsync_wake = match VSyncWake::new() {
            Ok(wake) => {
                *self.vsync_wake.borrow_mut() = wake.clone();
                wake
            }
            Err(error) => {
                log::warn!("no wake of its own for the vsync thread: {error:#}");
                self.vsync_wake.borrow().clone()
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        *self.inner.state.vsync_stop.borrow_mut() = Some(VSyncStop {
            stop: stop.clone(),
            wake: vsync_wake.clone(),
        });
        let mut directx_device = directx_devices;
        let platform_window: SafeHwnd = self.handle.into();
        let validation_number = self.inner.validation_number;
        let all_windows = Arc::downgrade(&self.raw_window_handles);
        let invalidate_devices = self.invalidate_devices.clone();

        std::thread::Builder::new()
            .name("VSyncProvider".to_owned())
            .spawn(move || {
                let vsync_provider = VSyncProvider::new();
                let mut device_removed = DeviceRemovedEvent::register(&directx_device.device);
                loop {
                    // Arke: sleep while no visible window needs frames, instead of waking the UI
                    // thread on every vblank (see `frame_gate.rs`).
                    let mut swap_chain_paced = false;
                    {
                        let Some(all_windows) = all_windows.upgrade() else {
                            break;
                        };
                        vsync_wake.reset();
                        // After the reset, so a stop signaled before it is still seen.
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        // Arke: a busy window whose swap chain is full doesn't tick (see
                        // `FrameLatency`); with nothing else ticking the thread sleeps on its
                        // swap chain too, and draws it as soon as it has room.
                        let mut ticking = false;
                        let mut full: SmallVec<[FullSwapChain; 2]> = SmallVec::new();
                        for window in all_windows.read().iter() {
                            if window.frames.is_idle() || !is_shown(window.as_raw()) {
                                continue;
                            }
                            match window.frame_latency.room() {
                                Ok(()) => {
                                    ticking = true;
                                    break;
                                }
                                Err(object) => full
                                    .push(FullSwapChain::new(window.frame_latency.clone(), object)),
                            }
                        }
                        drop(all_windows);
                        if !ticking && !invalidate_devices.load(Ordering::Acquire) {
                            match vsync_wake.wait(device_removed.as_ref(), &full) {
                                WakeReason::DeviceRemoved => {
                                    log::info!("device removed while no window was drawing")
                                }
                                WakeReason::SwapChainRoom => swap_chain_paced = true,
                                WakeReason::Notified => {}
                            }
                        }
                    }
                    // Arke: a swap chain that just got room was paced by the compositor already;
                    // waiting for the next vblank as well would show its frame one later.
                    let signal_source = if swap_chain_paced {
                        FrameRequestSource::NativeCallback
                    } else {
                        vsync_provider.wait_for_vsync()
                    };
                    let signal_at = PlatformFrameSignal::capture(scheduler::Instant::now);
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if check_device_lost(&directx_device.device)
                        || invalidate_devices.fetch_and(false, Ordering::Acquire)
                    {
                        if let Err(err) = handle_gpu_device_lost(
                            &mut directx_device,
                            platform_window.as_raw(),
                            validation_number,
                            &all_windows,
                        ) {
                            panic!("Device lost: {err}");
                        }
                        device_removed = DeviceRemovedEvent::register(&directx_device.device);
                    }
                    let Some(all_windows) = all_windows.upgrade() else {
                        break;
                    };
                    for hwnd in all_windows.read().iter() {
                        if !is_shown(hwnd.as_raw()) {
                            // Hidden windows may not consume WM_PAINT until shown again. Arke:
                            // nor are they invalidated; showing or restoring one wakes it
                            // (`report_visibility`).
                            hwnd.frame_signal.take();
                            continue;
                        }
                        if hwnd.frames.is_idle() {
                            continue;
                        }
                        // Arke: a frame drawn now would wait behind the one its swap chain still
                        // holds, and so would the input it shows: the window draws once there is
                        // room, on a later tick or when the thread wakes for it (above).
                        if hwnd.frame_latency.room().is_err() {
                            continue;
                        }
                        if let Some(signal_at) = signal_at {
                            hwnd.frame_signal.record(signal_at, signal_source);
                        }
                        unsafe {
                            RedrawWindow(Some(hwnd.as_raw()), None, None, RDW_INVALIDATE)
                                .ok()
                                .log_err();
                        }
                    }
                }
            })
            .unwrap();
    }
}

fn encode_restart_arguments(arguments: &[OsString]) -> OsString {
    // `Start-Process` accepts a single native command line, so quote each argument according to
    // the Windows argv parsing rules before passing the complete string through the environment.
    let mut encoded = Vec::new();

    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            encoded.push(b' ' as u16);
        }
        encoded.push(b'"' as u16);

        let mut backslash_count = 0;
        for code_unit in argument.encode_wide() {
            if code_unit == b'\\' as u16 {
                backslash_count += 1;
            } else {
                if code_unit == b'"' as u16 {
                    encoded.extend(std::iter::repeat_n(b'\\' as u16, backslash_count * 2 + 1));
                } else {
                    encoded.extend(std::iter::repeat_n(b'\\' as u16, backslash_count));
                }
                backslash_count = 0;
                encoded.push(code_unit);
            }
        }

        encoded.extend(std::iter::repeat_n(b'\\' as u16, backslash_count * 2));
        encoded.push(b'"' as u16);
    }

    OsString::from_wide(&encoded)
}

impl Platform for WindowsPlatform {
    fn platform_info(&self) -> gpui::PlatformInfo {
        gpui::PlatformInfo {
            os: gpui::OperatingSystem::Windows,
            target: gpui::PlatformTarget::Native,
        }
    }

    fn background_executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text_system.clone()
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(
            WindowsKeyboardLayout::new()
                .log_err()
                .unwrap_or(WindowsKeyboardLayout::unknown()),
        )
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        Rc::new(WindowsKeyboardMapper::new())
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .keyboard_layout_change
            .set(Some(callback));
    }

    fn on_thermal_state_change(&self, _callback: Box<dyn FnMut()>) {}

    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
        Task::ready(
            PowerRequest::prevent_idle_sleep(reason)
                .map(|request| ActivityGuard::new(move || drop(request))),
        )
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        if !self.headless {
            self.connect_initially();
        }
        on_finish_launching();
        // Arke: if launching opened no window, the devices are taken now (see `finish_attach`),
        // unless the app said it needs none until it asks for a window (a start in the
        // background) and the user is away: then they are let go unused, without waiting for
        // them.
        if !self.inner.release_gpu_if_idle() {
            self.finish_attach();
        }

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if !self.inner.translate_accelerator(&msg) {
                    _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        self.inner.with_callback(
            |callbacks| &callbacks.quit,
            |callback| {
                callback();
            },
        );
    }

    fn quit(&self) {
        self.foreground_executor()
            .spawn(async { unsafe { PostQuitMessage(0) } })
            .detach();
    }

    fn set_initial_windowing(&self, request: WindowingRequest) {
        *self.initial_windowing.borrow_mut() = Some(request);
    }

    fn request_windowing(&self, request: WindowingRequest) -> Task<Result<()>> {
        if self.headless {
            return Task::ready(Err(anyhow!(
                "a platform created headless can't switch windowing modes"
            )));
        }
        let windowed = self.is_windowed();
        Task::ready(match request {
            WindowingRequest::Headless if !windowed => Err(anyhow!("already headless")),
            WindowingRequest::Headless => {
                self.detach_gpu();
                Ok(())
            }
            WindowingRequest::Windowed(_) if windowed => Err(anyhow!("already windowed")),
            WindowingRequest::Windowed(environment) => {
                check_can_show_windows(&environment).and_then(|()| self.attach_gpu())
            }
        })
    }

    fn graphical_environment(&self) -> Option<GraphicalEnvironment> {
        self.is_windowed().then(GraphicalEnvironment::detect)
    }

    fn restart(&self, binary_path: Option<PathBuf>, arguments: Vec<OsString>) {
        let pid = std::process::id();
        let Some(app_path) = binary_path.or(self.app_path().log_err()) else {
            return;
        };
        let script = r#"
            $pidToWaitFor = $env:ZED_RESTART_PID
            $exePath = $env:ZED_RESTART_EXECUTABLE
            $argumentList = $env:ZED_RESTART_ARGUMENTS

            [Environment]::SetEnvironmentVariable("ZED_RESTART_PID", $null)
            [Environment]::SetEnvironmentVariable("ZED_RESTART_EXECUTABLE", $null)
            [Environment]::SetEnvironmentVariable("ZED_RESTART_ARGUMENTS", $null)

            while ($true) {
                $process = Get-Process -Id $pidToWaitFor -ErrorAction SilentlyContinue
                if (-not $process) {
                    if ([string]::IsNullOrEmpty($argumentList)) {
                        Start-Process -FilePath $exePath
                    } else {
                        Start-Process -FilePath $exePath -ArgumentList $argumentList
                    }
                    break
                }
                Start-Sleep -Seconds 0.1
            }
            "#;

        // Defer spawning to the foreground executor so it runs after the
        // current `AppCell` borrow is released. On Windows, `Command::spawn()`
        // can pump the Win32 message loop (via `CreateProcessW`), which
        // re-enters message handling possibly resulting in another mutable
        // borrow of the `AppCell` ending up with a double borrow panic
        let Some(powershell) = get_powershell() else {
            log::error!("failed to restart: PowerShell is unavailable");
            return;
        };
        self.foreground_executor
            .spawn(async move {
                let mut command = new_std_command(powershell);
                let arguments = encode_restart_arguments(&arguments);
                command
                    .arg("-command")
                    .arg(script)
                    .env("ZED_RESTART_PID", pid.to_string())
                    .env("ZED_RESTART_EXECUTABLE", app_path)
                    .env("ZED_RESTART_ARGUMENTS", arguments);
                #[allow(
                    clippy::disallowed_methods,
                    reason = "We are restarting ourselves, using std command thus is fine"
                )]
                let restart_process = command.spawn();

                match restart_process {
                    Ok(_) => unsafe { PostQuitMessage(0) },
                    Err(e) => log::error!("failed to spawn restart script: {:?}", e),
                }
            })
            .detach();
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn hide(&self) {}

    // todo(windows)
    fn hide_other_apps(&self) {
        unimplemented!()
    }

    // todo(windows)
    fn unhide_other_apps(&self) {
        unimplemented!()
    }

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        WindowsDisplay::displays()
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        WindowsDisplay::primary_monitor().map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .displays_changed
            .set(Some(callback));
    }

    #[cfg(feature = "screen-capture")]
    fn is_screen_capture_supported(&self) -> bool {
        true
    }

    #[cfg(feature = "screen-capture")]
    fn screen_capture_sources(
        &self,
    ) -> futures::channel::oneshot::Receiver<Result<Vec<Rc<dyn ScreenCaptureSource>>>> {
        gpui::scap_screen_capture::scap_screen_sources(&self.foreground_executor)
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        let active_window_hwnd = unsafe { GetActiveWindow() };
        self.window_from_hwnd(active_window_hwnd)
            .map(|inner| inner.handle)
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        if !self.is_windowed() {
            return Err(anyhow!("cannot open windows while headless"));
        }
        // Arke: a window is coming, so the devices stay (see `release_gpu_if_idle`), also when no
        // `prepare_gpu` said so. Before the window is made, so a release asked for earlier and
        // handled meanwhile doesn't let go of what its renderer is made with.
        GpuWanted::not_idle();
        self.inner.state.gpu_memory_released.set(false);
        // Arke: the first window, or the first after the devices were let go, waits for the
        // devices made on another thread.
        self.finish_attach();
        // Arke: a popup is owned by the window it is anchored to.
        let popup_owner = match &options.kind {
            WindowKind::AnchoredPopup(popup) => self
                .raw_window_handles
                .read()
                .iter()
                .map(TrackedWindow::as_raw)
                .find(|&hwnd| {
                    self.window_from_hwnd(hwnd)
                        .is_some_and(|window| window.handle == popup.parent)
                }),
            _ => None,
        };
        let window =
            WindowsWindow::new(handle, options, self.generate_creation_info(), popup_owner)?;
        let handle = window.get_raw_handle();
        self.raw_window_handles.write().push(TrackedWindow {
            handle: handle.into(),
            frame_signal: window.state.frame_signal.clone(),
            frames: window.state.frames.clone(),
            frame_latency: window.state.renderer.borrow().frame_latency(),
        });

        Ok(Box::new(window))
    }

    fn window_appearance(&self) -> WindowAppearance {
        system_appearance().log_err().unwrap_or_default()
    }

    fn open_url(&self, url: &str) {
        if url.is_empty() {
            return;
        }
        let url_string = url.to_string();
        self.background_executor()
            .spawn(async move {
                open_target(&url_string)
                    .with_context(|| format!("Opening url: {}", url_string))
                    .log_err();
            })
            .detach();
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.inner.state.callbacks.open_urls.set(Some(callback));
    }

    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> Receiver<Result<Option<Vec<PathBuf>>>> {
        let owner = self
            .find_current_active_window()
            .and_then(|hwnd| self.window_from_hwnd(hwnd))
            .map(|window| window.dialog_owner.clone());
        crate::dialog::show_dialog(owner, &self.foreground_executor, move |window| {
            file_open_dialog(options, Some(window))
        })
    }

    fn prompt_for_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> Receiver<Result<Option<PathBuf>>> {
        let directory = directory.to_owned();
        let suggested_name = suggested_name.map(|s| s.to_owned());
        let owner = self
            .find_current_active_window()
            .and_then(|hwnd| self.window_from_hwnd(hwnd))
            .map(|window| window.dialog_owner.clone());
        crate::dialog::show_dialog(owner, &self.foreground_executor, move |window| {
            file_save_dialog(directory, suggested_name, Some(window))
        })
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        // The FOS_PICKFOLDERS flag toggles between "only files" and "only folders".
        false
    }

    fn reveal_path(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        self.background_executor()
            .spawn(async move {
                open_target_in_explorer(&path)
                    .with_context(|| format!("Revealing path {} in explorer", path.display()))
                    .log_err();
            })
            .detach();
    }

    fn open_with_system(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        self.background_executor()
            .spawn(async move {
                open_target(&path)
                    .with_context(|| format!("Opening {} with system", path.display()))
                    .log_err();
            })
            .detach();
    }

    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.state.callbacks.quit.set(Some(callback));
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.callbacks.reopen.set(Some(callback));
    }

    fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.callbacks.system_sleep.set(Some(callback));
    }

    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.callbacks.system_wake.set(Some(callback));
        let mut notification = self.suspend_resume_notification.borrow_mut();
        if notification.is_none() {
            *notification = unsafe {
                // SAFETY: self.handle is the platform window receiving WM_POWERBROADCAST.
                RegisterSuspendResumeNotification(
                    HANDLE(self.handle.0),
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
                .log_err()
            };
        }
    }

    fn power_mode(&self) -> PowerMode {
        if self.inner.state.low_power_mode_enabled.get() {
            PowerMode::LowPower
        } else {
            PowerMode::HighPower
        }
    }

    fn on_power_mode_change(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .low_power_mode_change
            .set(Some(callback));
        let mut notification = self.power_saving_notification.borrow_mut();
        if notification.is_none() {
            *notification = unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(self.handle.0),
                    &GUID_POWER_SAVING_STATUS,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
                .log_err()
            };
        }
    }

    fn set_app_identity(&self, identifier: &str, name: &str) {
        // If the process has package identity, it's automatally granted an AUMID by the system.
        if self.has_package_identity {
            return;
        }

        let identifier_utf16 = windows::core::HSTRING::from(identifier);
        // SAFETY: `identifier_utf16` outlives the call and is null-terminated.
        if let Err(error) = unsafe {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                windows::core::PCWSTR(identifier_utf16.as_ptr()),
            )
        } {
            log::warn!("failed to set the process AppUserModelID: {error}");
        }
        *self.app_identity.borrow_mut() = Some((identifier.to_string(), name.to_string()));
    }

    fn show_system_notification(&self, notification: gpui::SystemNotification) {
        let app_identity = self.app_identity.borrow().clone();
        self.system_notifications
            .borrow_mut()
            .show(
                self.has_package_identity,
                app_identity
                    .as_ref()
                    .map(|(identifier, name)| (identifier.as_str(), name.as_str())),
                notification,
            )
            .log_err();
    }

    fn dismiss_system_notification(&self, tag: &str) -> Task<()> {
        self.system_notifications.borrow_mut().dismiss(tag);
        Task::ready(())
    }

    fn on_system_notification_response(
        &self,
        callback: Box<dyn FnMut(gpui::SystemNotificationResponse)>,
    ) {
        self.system_notifications
            .borrow_mut()
            .on_response(&self.foreground_executor, callback);
    }

    fn set_menus(&self, menus: Vec<Menu>, _keymap: &Keymap) {
        *self.inner.state.menus.borrow_mut() = menus.into_iter().map(|menu| menu.owned()).collect();
    }

    fn get_menus(&self) -> Option<Vec<OwnedMenu>> {
        Some(self.inner.state.menus.borrow().clone())
    }

    fn set_dock_menu(&self, menus: Vec<MenuItem>, _keymap: &Keymap) {
        self.set_dock_menus(menus);
    }

    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.inner
            .state
            .callbacks
            .app_menu_action
            .set(Some(callback));
    }

    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .callbacks
            .will_open_app_menu
            .set(Some(callback));
    }

    fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>) {
        self.inner
            .state
            .callbacks
            .validate_app_menu_command
            .set(Some(callback));
    }

    fn app_path(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }

    // todo(windows)
    fn path_for_auxiliary_executable(&self, _name: &str) -> Result<PathBuf> {
        anyhow::bail!("not yet implemented");
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        let hcursor = load_cursor(style);
        if self.inner.state.current_cursor.get().map(|c| c.0) != hcursor.map(|c| c.0) {
            self.post_message(
                WM_GPUI_CURSOR_STYLE_CHANGED,
                WPARAM(self.inner.validation_number),
                LPARAM(hcursor.map_or(0, |c| c.0 as isize)),
            );
            self.inner.state.current_cursor.set(hcursor);
        }
    }

    fn hide_cursor_until_mouse_moves(&self) {
        if !self
            .inner
            .state
            .cursor_visible
            .swap(false, Ordering::Relaxed)
        {
            return;
        }

        for handle in self.raw_window_handles.read().iter() {
            let Some(window) = window_from_hwnd(handle.as_raw()) else {
                continue;
            };
            if window.state.hovered.get() {
                unsafe { SetCursor(None) };
                break;
            }
        }
    }

    fn is_cursor_visible(&self) -> bool {
        self.inner.state.cursor_visible.load(Ordering::Relaxed)
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        should_auto_hide_scrollbars().log_err().unwrap_or(false)
    }

    fn drag_threshold(&self) -> Size<Pixels> {
        use windows::Win32::UI::{
            HiDpi::GetSystemMetricsForDpi,
            WindowsAndMessaging::{SM_CXDRAG, SM_CYDRAG},
        };
        // Logical pixels: the metric at 96 DPI follows the user's setting, and GPUI's scale
        // factor turns it into the physical distance Windows itself uses.
        let (width, height) = unsafe {
            (
                GetSystemMetricsForDpi(SM_CXDRAG, 96),
                GetSystemMetricsForDpi(SM_CYDRAG, 96),
            )
        };
        if width > 0 && height > 0 {
            size(px(width as f32), px(height as f32))
        } else {
            size(px(2.), px(2.))
        }
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        write_to_clipboard(item);
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        read_from_clipboard()
    }

    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        // CredWriteW rejects larger blobs with the opaque RPC error
        // 0x800706F7 "The stub received bad data", so fail with a clear
        // message instead.
        if password.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Task::ready(Err(anyhow!(
                "credential for {url} is {} bytes, which exceeds the Windows Credential Manager limit of {CRED_MAX_CREDENTIAL_BLOB_SIZE} bytes",
                password.len()
            )));
        }
        let password = password.to_vec();
        let mut username = username.encode_utf16().chain(Some(0)).collect_vec();
        let mut target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        self.background_executor().spawn(async move {
            let credentials = CREDENTIALW {
                LastWritten: unsafe { GetSystemTimeAsFileTime() },
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR::from_raw(target_name.as_mut_ptr()),
                CredentialBlobSize: password.len() as u32,
                CredentialBlob: password.as_ptr() as *mut _,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: PWSTR::from_raw(username.as_mut_ptr()),
                ..CREDENTIALW::default()
            };
            unsafe {
                CredWriteW(&credentials, 0).map_err(|err| {
                    anyhow!(
                        "Failed to write credentials to Windows Credential Manager: {}",
                        err,
                    )
                })?;
            }
            Ok(())
        })
    }

    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        let target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        self.background_executor().spawn(async move {
            let mut credentials: *mut CREDENTIALW = std::ptr::null_mut();
            let result = unsafe {
                CredReadW(
                    PCWSTR::from_raw(target_name.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                    &mut credentials,
                )
            };

            if let Err(err) = result {
                // ERROR_NOT_FOUND means the credential doesn't exist.
                // Return Ok(None) to match macOS and Linux behavior.
                if err.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Ok(None);
                }
                return Err(err.into());
            }

            if credentials.is_null() {
                return Ok(None);
            }

            // SAFETY: `CredReadW` succeeded, so this points to a valid `CREDENTIALW` until `CredFree` below.
            let result = unsafe { username_and_password(&*credentials) };
            unsafe { CredFree(credentials as *const _ as _) };
            result.map(Some)
        })
    }

    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        let target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        self.background_executor().spawn(async move {
            unsafe {
                CredDeleteW(
                    PCWSTR::from_raw(target_name.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                )?
            };
            Ok(())
        })
    }

    fn register_url_scheme(&self, _: &str) -> Task<anyhow::Result<()>> {
        Task::ready(Err(anyhow!("register_url_scheme unimplemented")))
    }

    fn perform_dock_menu_action(&self, action: usize) {
        unsafe {
            PostMessageW(
                Some(self.handle),
                WM_GPUI_DOCK_MENU_ACTION,
                WPARAM(self.inner.validation_number),
                LPARAM(action as isize),
            )
            .log_err();
        }
    }

    fn update_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Vec<SmallVec<[PathBuf; 2]>>,
    ) -> Task<Vec<SmallVec<[PathBuf; 2]>>> {
        self.update_jump_list(menus, entries)
    }
}

impl WindowsPlatformInner {
    fn new(context: &mut PlatformWindowCreateContext) -> Result<Rc<Self>> {
        let state = WindowsPlatformState::new(context.directx_devices.take());
        Ok(Rc::new(Self {
            state,
            raw_window_handles: context.raw_window_handles.clone(),
            dispatcher: context
                .dispatcher
                .as_ref()
                .context("missing dispatcher")?
                .clone(),
            validation_number: context.validation_number,
            main_receiver: context
                .main_receiver
                .take()
                .context("missing main receiver")?,
        }))
    }

    fn window_from_hwnd(&self, hwnd: HWND) -> Option<Rc<WindowsWindowInner>> {
        self.raw_window_handles
            .upgrade()?
            .read()
            .iter()
            .find(|window| window.as_raw() == hwnd)
            .and_then(|window| window_from_hwnd(window.as_raw()))
    }

    fn translate_accelerator(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN && msg.message != WM_SYSKEYDOWN {
            return false;
        }

        // Arke: key presses are handled here, before any window procedure (see `ui_activity.rs`).
        let _busy = crate::ui_activity::message(msg.message);
        self.window_from_hwnd(msg.hwnd)
            .is_some_and(|window| window.handle_keydown_msg(msg.wParam, msg.lParam) == Some(0))
    }

    /// Calls `project` to project to the corresponding callback field, removes it from callbacks, calls `f` with the callback and then puts the callback back.
    fn with_callback<T>(
        &self,
        project: impl Fn(&PlatformCallbacks) -> &Cell<Option<T>>,
        f: impl FnOnce(&mut T),
    ) {
        let callback = project(&self.state.callbacks).take();
        if let Some(mut callback) = callback {
            f(&mut callback);
            project(&self.state.callbacks).set(Some(callback));
        }
    }

    fn handle_msg(
        self: &Rc<Self>,
        handle: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let handled = match msg {
            WM_GPUI_CLOSE_ONE_WINDOW
            | WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD
            | WM_GPUI_DOCK_MENU_ACTION
            | WM_GPUI_KEYBOARD_LAYOUT_CHANGED
            | WM_GPUI_DISPLAYS_CHANGED
            | WM_GPUI_GPU_DEVICE_LOST
            | WM_GPUI_RELEASE_GPU => self.handle_gpui_events(handle, msg, wparam, lparam),
            WM_POWERBROADCAST => self.handle_power_broadcast(wparam, lparam),
            // Arke: see `watch_presence`.
            WM_WTSSESSION_CHANGE => self.handle_session_change(wparam),
            WM_DISPLAYCHANGE => self.handle_display_change(handle),
            WM_QUERYENDSESSION => Some(1),
            WM_ENDSESSION if wparam.0 != 0 => self.handle_end_session(),
            _ => None,
        };
        if let Some(result) = handled {
            LRESULT(result)
        } else {
            unsafe { DefWindowProcW(handle, msg, wparam, lparam) }
        }
    }

    fn handle_gpui_events(
        &self,
        _handle: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 != self.validation_number {
            log::error!("Wrong validation number while processing message: {message}");
            return None;
        }
        match message {
            WM_GPUI_CLOSE_ONE_WINDOW => {
                // Arke: with no window left, the GPU memory they used is given back (see
                // `release_gpu_if_idle`).
                if self.close_one_window(HWND(lparam.0 as _)) {
                    self.release_gpu_if_idle();
                }
                Some(0)
            }
            // Arke: the app needs no GPU until it asks for a window, or the last renderer is gone.
            WM_GPUI_RELEASE_GPU => {
                self.release_gpu_if_idle();
                Some(0)
            }
            WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD => self.run_foreground_task(),
            WM_GPUI_DOCK_MENU_ACTION => self.handle_dock_action_event(lparam.0 as _),
            WM_GPUI_KEYBOARD_LAYOUT_CHANGED => self.handle_keyboard_layout_change(),
            WM_GPUI_DISPLAYS_CHANGED => self.handle_displays_changed(),
            WM_GPUI_GPU_DEVICE_LOST => self.handle_device_lost(lparam),
            _ => unreachable!(),
        }
    }

    fn handle_display_change(&self, handle: HWND) -> Option<isize> {
        // Broadcasts can be delivered while the app is mid-update, e.g. inside a
        // COM call, so report the change from the message loop instead.
        unsafe {
            PostMessageW(
                Some(handle),
                WM_GPUI_DISPLAYS_CHANGED,
                WPARAM(self.validation_number),
                LPARAM(0),
            )
            .log_err();
        }
        Some(0)
    }

    fn handle_displays_changed(&self) -> Option<isize> {
        self.with_callback(
            |callbacks| &callbacks.displays_changed,
            |callback| callback(),
        );
        Some(0)
    }

    fn handle_end_session(&self) -> Option<isize> {
        let mut shutdown_completed = false;
        self.with_callback(
            |callbacks| &callbacks.quit,
            |callback| shutdown_completed = callback(),
        );
        log::logger().flush();
        if shutdown_completed {
            std::process::exit(0);
        }

        // Shutdown couldn't run synchronously, since the AppCell is already borrowed.
        // Windows may terminate the application as soon as we return from this handler, but if we post a WM_QUIT message now,
        // we may get to gracefully shut down the app before we're terminated by the OS.
        unsafe { PostQuitMessage(0) };
        Some(0)
    }

    /// Arke: once no window is left, its renderer included, gives back what the GPU still holds
    /// for the closed windows. Upstream kept it all until the next window drew: with nothing
    /// drawing, Direct3D never flushes the objects released meanwhile.
    ///
    /// If the app said it needs no GPU until it asks for a window (`release_gpu_when_idle`: the
    /// last window closed and its background work is done) and the user is away (`Presence`:
    /// the session locked, the display off, the system going to sleep), the devices go too, and
    /// with them the driver's threads, timers and memory pools: vsync stops and the platform stays
    /// windowed, so the next window makes them again (`finish_attach`), from devices made ahead
    /// when the user came back (`user_back`) or when the window was asked for (`prepare_gpu`).
    /// While the user is present the devices stay, since making them again is what a window
    /// opened from the background would wait for, and only the memory goes
    /// ([`DirectXDevices::release_idle_memory`]).
    ///
    /// Called on each event that can complete "no window, nothing needs one, and the user away":
    /// the last window's close message, the last renderer dropped (whichever comes last; the
    /// renderer can outlive the message), the app's request, the user going away, and the end of
    /// launching. Returns whether the devices are let go.
    fn release_gpu_if_idle(&self) -> bool {
        let no_window = self
            .raw_window_handles
            .upgrade()
            .is_some_and(|windows| windows.read().is_empty());
        if !no_window || live_renderers() != 0 || !self.state.is_windowed() {
            return false;
        }
        if GpuWanted::is_idle() {
            self.watch_presence();
        }
        match GpuWanted::let_go() {
            LetGo::Already => true,
            LetGo::Now(why) => {
                let started = Instant::now();
                // What the last frames left bound goes with the devices.
                if let Some(devices) = self.state.directx_devices.borrow().as_ref() {
                    devices.release_idle_memory();
                }
                self.state.detach_gpu();
                // Still windowed: the next window makes them again.
                self.state.attach_pending.set(true);
                self.state.gpu_memory_released.set(false);
                log::info!(
                    "user away ({why}), no window open and none needed: GPU devices let go in \
                     {:.1} ms",
                    started.elapsed().as_secs_f64() * 1000.0
                );
                true
            }
            LetGo::Keep => {
                // Once per time no window is open: both events above can find it so.
                if let Some(devices) = self.state.directx_devices.borrow().as_ref()
                    && !self.state.gpu_memory_released.replace(true)
                {
                    let started = Instant::now();
                    devices.release_idle_memory();
                    log::info!(
                        "no window open: GPU memory released in {:.1} ms",
                        started.elapsed().as_secs_f64() * 1000.0
                    );
                }
                false
            }
        }
    }

    /// Arke: follows the session's lock and the display's state for [`Presence`], from the first
    /// time the app says it needs no GPU: an app that never does registers nothing. Sleep and
    /// resume come with the suspend-resume notification GPUI registers anyway (`on_system_wake`).
    /// Windows sends the display's state as soon as it is registered; the session is taken to be
    /// unlocked until it says otherwise, which holds where the app asks: after its last window
    /// closed, or at a start in the background at sign-in.
    fn watch_presence(&self) {
        if self.state.presence_watched.replace(true) {
            return;
        }
        let hwnd = self.dispatcher.platform_window_handle.as_raw();
        unsafe {
            *self.state.display_notification.borrow_mut() = RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .log_err();
            WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).log_err();
        }
    }

    /// Arke: what [`Presence`] says changed. The user going away may let the devices go now
    /// (`release_gpu_if_idle`); coming back makes them again ahead if they were let go, so the
    /// next window finds them ready (`GpuWanted::user_back`).
    fn presence_changed(&self, change: impl FnOnce(&mut Presence)) {
        let before = self.state.presence.get();
        let mut now = before;
        change(&mut now);
        self.state.presence.set(now);
        match (before.away(), now.away()) {
            (None, Some(why)) => {
                GpuWanted::set_away(Some(why));
                self.release_gpu_if_idle();
                tell_presence(Some(why));
            }
            (Some(_), None) => {
                GpuWanted::user_back();
                tell_presence(None);
            }
            // Still away, for another reason now.
            (Some(_), Some(why)) => GpuWanted::set_away(Some(why)),
            (None, None) => {}
        }
    }

    /// Arke: the session was locked or unlocked (`WTSRegisterSessionNotification`).
    fn handle_session_change(&self, wparam: WPARAM) -> Option<isize> {
        match wparam.0 as u32 {
            WTS_SESSION_LOCK => self.presence_changed(|p| p.locked = true),
            WTS_SESSION_UNLOCK => self.presence_changed(|p| p.locked = false),
            _ => {}
        }
        Some(0)
    }

    fn close_one_window(&self, target_window: HWND) -> bool {
        let Some(all_windows) = self.raw_window_handles.upgrade() else {
            log::error!("Failed to upgrade raw window handles");
            return false;
        };
        let mut lock = all_windows.write();
        let index = lock
            .iter()
            .position(|handle| handle.as_raw() == target_window)
            .unwrap();
        lock.remove(index);

        lock.is_empty()
    }

    #[inline]
    fn run_foreground_task(&self) -> Option<isize> {
        const MAIN_TASK_TIMEOUT: u128 = 10;

        let start = std::time::Instant::now();
        'tasks: loop {
            'timeout_loop: loop {
                if start.elapsed().as_millis() >= MAIN_TASK_TIMEOUT {
                    log::debug!("foreground task timeout reached");
                    // we spent our budget on gpui tasks, we likely have a lot of work queued so drain system events first to stay responsive
                    // then quit out of foreground work to allow us to process other gpui events first before returning back to foreground task work
                    // if we don't we might not for example process window quit events
                    let mut msg = MSG::default();
                    let process_message = |msg: &_| {
                        if !self.translate_accelerator(msg) {
                            _ = unsafe { TranslateMessage(msg) };
                            unsafe { DispatchMessageW(msg) };
                        }
                    };
                    let peek_msg = |msg: &mut _, msg_kind| unsafe {
                        PeekMessageW(msg, None, 0, 0, PM_REMOVE | msg_kind).as_bool()
                    };
                    // We need to process a paint message here as otherwise we will re-enter `run_foreground_task` before painting if we have work remaining.
                    // The reason for this is that windows prefers custom application message processing over system messages.
                    if peek_msg(&mut msg, PM_QS_PAINT) {
                        process_message(&msg);
                    }
                    while peek_msg(&mut msg, PM_QS_INPUT) {
                        process_message(&msg);
                    }
                    // Allow the main loop to process other gpui events before going back into `run_foreground_task`
                    unsafe {
                        if let Err(_) = PostMessageW(
                            Some(self.dispatcher.platform_window_handle.as_raw()),
                            WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD,
                            WPARAM(self.validation_number),
                            LPARAM(0),
                        ) {
                            self.dispatcher.wake_posted.store(false, Ordering::Release);
                        };
                    }
                    break 'tasks;
                }
                let mut main_receiver = self.main_receiver.clone();
                match main_receiver.try_pop() {
                    Ok(Some(runnable)) => run_marked(runnable),
                    _ => break 'timeout_loop,
                }
            }

            // Someone could enqueue a Runnable here. The flag is still true, so they will not PostMessage.
            // We need to check for those Runnables after we clear the flag.
            self.dispatcher.wake_posted.store(false, Ordering::Release);
            let mut main_receiver = self.main_receiver.clone();
            match main_receiver.try_pop() {
                Ok(Some(runnable)) => {
                    self.dispatcher.wake_posted.store(true, Ordering::Release);

                    run_marked(runnable);
                }
                _ => break 'tasks,
            }
        }

        Some(0)
    }

    fn handle_dock_action_event(&self, action_idx: usize) -> Option<isize> {
        let Some(action) = self
            .state
            .jump_list
            .borrow()
            .dock_menus
            .get(action_idx)
            .map(|dock_menu| dock_menu.action.boxed_clone())
        else {
            log::error!("Dock menu for index {action_idx} not found");
            return Some(1);
        };
        self.with_callback(
            |callbacks| &callbacks.app_menu_action,
            |callback| callback(&*action),
        );
        Some(0)
    }

    fn handle_keyboard_layout_change(&self) -> Option<isize> {
        self.with_callback(
            |callbacks| &callbacks.keyboard_layout_change,
            |callback| callback(),
        );
        Some(0)
    }

    fn handle_power_broadcast(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        match wparam.0 as u32 {
            PBT_APMSUSPEND => {
                self.with_callback(|callbacks| &callbacks.system_sleep, |callback| callback());
                // Arke: see `Presence`.
                self.presence_changed(|p| p.asleep = true);
            }
            PBT_APMRESUMEAUTOMATIC => {
                // Arke: see `Presence`. Before the app hears of it, so devices made ahead start
                // as early as they can.
                self.presence_changed(|p| p.asleep = false);
                self.with_callback(|callbacks| &callbacks.system_wake, |callback| callback());
            }
            PBT_POWERSETTINGCHANGE => {
                if let Some(enabled) = unsafe { power_saving_status(lparam) } {
                    if self.state.low_power_mode_enabled.replace(enabled) != enabled {
                        self.with_callback(
                            |callbacks| &callbacks.low_power_mode_change,
                            |callback| callback(),
                        );
                    }
                }
                // Arke: see `Presence`: 0 is off, 1 on, 2 dimmed.
                if let Some(state) = unsafe { power_setting(lparam, &GUID_CONSOLE_DISPLAY_STATE) } {
                    self.presence_changed(|p| p.display_off = state == 0);
                }
            }
            _ => {}
        }
        Some(1)
    }

    fn handle_device_lost(&self, lparam: LPARAM) -> Option<isize> {
        let directx_devices = lparam.0 as *const DirectXDevices;
        let directx_devices = unsafe { &*directx_devices };
        let mut current = self.state.directx_devices.borrow_mut();
        // The platform may have switched to headless while the device was being recovered.
        if current.is_some() {
            *current = Some(directx_devices.clone());
        }

        Some(0)
    }
}

unsafe fn power_saving_status(lparam: LPARAM) -> Option<bool> {
    // Arke: read through `power_setting`, which the display state uses too.
    match unsafe { power_setting(lparam, &GUID_POWER_SAVING_STATUS) }? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Arke: the value of the 32-bit power setting `guid` a `PBT_POWERSETTINGCHANGE` carries, or
/// `None` if it carries another.
unsafe fn power_setting(lparam: LPARAM, guid: &GUID) -> Option<u32> {
    let setting = unsafe { (lparam.0 as *const POWERBROADCAST_SETTING).as_ref()? };
    if setting.PowerSetting != *guid || setting.DataLength != 4 {
        return None;
    }
    Some(unsafe {
        std::ptr::addr_of!(setting.Data)
            .cast::<u32>()
            .read_unaligned()
    })
}

impl Drop for WindowsPlatform {
    fn drop(&mut self) {
        if let Some(stop) = self.inner.state.vsync_stop.borrow_mut().take() {
            stop.signal();
        }
        // Arke: nothing posts to this platform's window any longer.
        GpuWanted::platform_window_gone(self.handle);
        unsafe {
            if let Some(notification) = self.suspend_resume_notification.borrow_mut().take() {
                // SAFETY: notification was returned by RegisterSuspendResumeNotification.
                UnregisterSuspendResumeNotification(notification).log_err();
            }
            if let Some(notification) = self.power_saving_notification.borrow_mut().take() {
                UnregisterPowerSettingNotification(notification).log_err();
            }
            // Arke: see `watch_presence`.
            if let Some(notification) = self.inner.state.display_notification.borrow_mut().take() {
                UnregisterPowerSettingNotification(notification).log_err();
            }
            if self.inner.state.presence_watched.get() {
                WTSUnRegisterSessionNotification(self.handle).log_err();
            }
            DestroyWindow(self.handle)
                .context("Destroying platform window")
                .log_err();
            OleUninitialize();
        }
    }
}

pub(crate) struct WindowCreationInfo {
    pub(crate) icon: HICON,
    pub(crate) executor: ForegroundExecutor,
    pub(crate) current_cursor: Option<HCURSOR>,
    pub(crate) cursor_visible: Arc<AtomicBool>,
    pub(crate) drop_target_helper: IDropTargetHelper,
    pub(crate) validation_number: usize,
    pub(crate) main_receiver: PriorityQueueReceiver<RunnableVariant>,
    pub(crate) platform_window_handle: HWND,
    pub(crate) disable_direct_composition: bool,
    pub(crate) directx_devices: DirectXDevices,
    /// Flag to instruct the `VSyncProvider` thread to invalidate the directx devices
    /// as resizing them has failed, causing us to have lost at least the render target.
    pub(crate) invalidate_devices: Arc<AtomicBool>,
    /// Shared with [`WindowsPlatformState::draw_coordinator`] and every other window.
    pub(crate) draw_coordinator: Rc<DrawCoordinator>,
    /// Arke: wakes the vsync thread when the window needs frames.
    pub(crate) vsync_wake: Arc<VSyncWake>,
}

struct PlatformWindowCreateContext {
    inner: Option<Result<Rc<WindowsPlatformInner>>>,
    raw_window_handles: std::sync::Weak<RwLock<SmallVec<[TrackedWindow; 4]>>>,
    validation_number: usize,
    main_sender: Option<PriorityQueueSender<RunnableVariant>>,
    main_receiver: Option<PriorityQueueReceiver<RunnableVariant>>,
    directx_devices: Option<DirectXDevices>,
    dispatcher: Option<Arc<WindowsDispatcher>>,
}

fn has_package_identity() -> bool {
    let mut package_full_name_length = 0;
    let result = unsafe {
        windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName(
            &mut package_full_name_length,
            None,
        )
    };
    if result == ERROR_INSUFFICIENT_BUFFER {
        true
    } else if result == APPMODEL_ERROR_NO_PACKAGE {
        false
    } else {
        log::warn!("failed to determine whether the process has package identity: {result:?}");
        false
    }
}

fn open_target(target: impl AsRef<OsStr>) -> Result<()> {
    let target = target.as_ref();
    let ret = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(target),
            None,
            None,
            SW_SHOWDEFAULT,
        )
    };
    if ret.0 as isize <= 32 {
        Err(anyhow::anyhow!(
            "Unable to open target: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

fn open_target_in_explorer(target: &Path) -> Result<()> {
    let dir = target.parent().context("No parent folder found")?;
    let desktop = unsafe { SHGetDesktopFolder()? };

    let mut dir_item = std::ptr::null_mut();
    unsafe {
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(dir),
            None,
            &mut dir_item,
            std::ptr::null_mut(),
        )?;
    }

    let mut file_item = std::ptr::null_mut();
    unsafe {
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(target),
            None,
            &mut file_item,
            std::ptr::null_mut(),
        )?;
    }

    let highlight = [file_item as *const _];
    unsafe { SHOpenFolderAndSelectItems(dir_item as _, Some(&highlight), 0) }.or_else(|err| {
        if err.code().0 == ERROR_FILE_NOT_FOUND.0 as i32 {
            // On some systems, the above call mysteriously fails with "file not
            // found" even though the file is there.  In these cases, ShellExecute()
            // seems to work as a fallback (although it won't select the file).
            open_target(dir).context("Opening target parent folder")
        } else {
            Err(anyhow::anyhow!("Can not open target path: {}", err))
        }
    })
}

fn file_open_dialog(
    options: PathPromptOptions,
    window: Option<HWND>,
) -> Result<Option<Vec<PathBuf>>> {
    let folder_dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)? };

    let mut dialog_options = FOS_FILEMUSTEXIST;
    if options.multiple {
        dialog_options |= FOS_ALLOWMULTISELECT;
    }
    if options.directories {
        dialog_options |= FOS_PICKFOLDERS;
    }

    unsafe {
        folder_dialog.SetOptions(dialog_options)?;

        if let Some(prompt) = options.prompt {
            let prompt: &str = &prompt;
            folder_dialog.SetOkButtonLabel(&HSTRING::from(prompt))?;
        }

        if let Err(error) = folder_dialog.Show(window) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(error.into());
        }
    }

    let results = unsafe { folder_dialog.GetResults()? };
    let file_count = unsafe { results.GetCount()? };
    if file_count == 0 {
        return Ok(None);
    }

    let mut paths = Vec::with_capacity(file_count as usize);
    for i in 0..file_count {
        let item = unsafe { results.GetItemAt(i)? };
        let path = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)?.to_string()? };
        paths.push(PathBuf::from(path));
    }

    Ok(Some(paths))
}

fn file_save_dialog(
    directory: PathBuf,
    suggested_name: Option<String>,
    window: Option<HWND>,
) -> Result<Option<PathBuf>> {
    let dialog: IFileSaveDialog = unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL)? };
    if !directory.to_string_lossy().is_empty()
        && let Some(full_path) = directory
            .canonicalize()
            .context("failed to canonicalize directory")
            .log_err()
    {
        let full_path = dunce::simplified(&full_path);
        let full_path_string = full_path.display().to_string();
        let path_item: IShellItem =
            unsafe { SHCreateItemFromParsingName(&HSTRING::from(full_path_string), None)? };
        unsafe {
            dialog
                .SetFolder(&path_item)
                .context("failed to set dialog folder")
                .log_err()
        };
    }

    if let Some(suggested_name) = suggested_name {
        unsafe {
            dialog
                .SetFileName(&HSTRING::from(suggested_name))
                .context("failed to set file name")
                .log_err()
        };
    }

    unsafe {
        dialog.SetFileTypes(&[Common::COMDLG_FILTERSPEC {
            pszName: windows::core::w!("All files"),
            pszSpec: windows::core::w!("*.*"),
        }])?;
        if let Err(error) = dialog.Show(window) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(error.into());
        }
    }
    let shell_item = unsafe { dialog.GetResult()? };
    let file_path_string = unsafe {
        let pwstr = shell_item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let string = pwstr.to_string()?;
        CoTaskMemFree(Some(pwstr.0 as _));
        string
    };
    Ok(Some(PathBuf::from(file_path_string)))
}

fn load_icon() -> Result<HICON> {
    let module = unsafe { GetModuleHandleW(None).context("unable to get module handle")? };
    let handle = unsafe {
        LoadImageW(
            Some(module.into()),
            windows::core::PCWSTR(1 as _),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .context("unable to load icon file")?
    };
    Ok(HICON(handle.0))
}

#[inline]
fn should_auto_hide_scrollbars() -> Result<bool> {
    let ui_settings = UISettings::new()?;
    Ok(ui_settings.AutoHideScrollBars()?)
}

/// Visible and not minimized: the windows the vsync thread ticks.
fn is_shown(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

fn check_device_lost(device: &ID3D11Device) -> bool {
    let device_state = unsafe { device.GetDeviceRemovedReason() };
    match device_state {
        Ok(_) => false,
        Err(err) => {
            log::error!("DirectX device lost detected: {:?}", err);
            true
        }
    }
}

/// Checks that this process can show windows in the session `environment` names.
fn check_can_show_windows(environment: &GraphicalEnvironment) -> Result<()> {
    let current = GraphicalEnvironment::detect().session_id;
    if let (Some(requested), Some(current)) = (environment.session_id, current)
        && requested != current
    {
        return Err(anyhow!(
            "windows can only be shown in this process's session ({current}), not session \
             {requested}"
        ));
    }
    if !is_window_station_visible() {
        return Err(anyhow!(
            "this process's window station is not interactive, so it can't show windows"
        ));
    }
    Ok(())
}

/// Whether this process's window station has a visible desktop. A service's, or an SSH login's,
/// doesn't.
fn is_window_station_visible() -> bool {
    use windows::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
    };

    let Ok(station) = (unsafe { GetProcessWindowStation() }) else {
        return false;
    };
    let mut flags = USEROBJECTFLAGS::default();
    // SAFETY: `flags` is valid for writes of the size passed.
    let result = unsafe {
        GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_FLAGS,
            Some(&mut flags as *mut USEROBJECTFLAGS as *mut std::ffi::c_void),
            std::mem::size_of::<USEROBJECTFLAGS>() as u32,
            None,
        )
    };
    result.is_ok() && flags.dwFlags & WSF_VISIBLE as u32 != 0
}

fn handle_gpu_device_lost(
    directx_devices: &mut DirectXDevices,
    platform_window: HWND,
    validation_number: usize,
    all_windows: &std::sync::Weak<RwLock<SmallVec<[TrackedWindow; 4]>>>,
) -> Result<()> {
    // Here we wait a bit to ensure the system has time to recover from the device lost state.
    // If we don't wait, the final drawing result will be blank.
    std::thread::sleep(std::time::Duration::from_millis(350));

    *directx_devices = try_to_recover_from_device_lost(|| {
        DirectXDevices::new().context("Failed to recreate new DirectX devices after device lost")
    })?;
    log::info!("DirectX devices successfully recreated.");

    let lparam = LPARAM(directx_devices as *const _ as _);
    unsafe {
        SendMessageW(
            platform_window,
            WM_GPUI_GPU_DEVICE_LOST,
            Some(WPARAM(validation_number)),
            Some(lparam),
        );
    }

    if let Some(all_windows) = all_windows.upgrade() {
        for window in all_windows.read().iter() {
            unsafe {
                SendMessageW(
                    window.as_raw(),
                    WM_GPUI_GPU_DEVICE_LOST,
                    Some(WPARAM(validation_number)),
                    Some(lparam),
                );
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        for window in all_windows.read().iter() {
            unsafe {
                SendMessageW(
                    window.as_raw(),
                    WM_GPUI_FORCE_UPDATE_WINDOW,
                    Some(WPARAM(validation_number)),
                    None,
                );
            }
        }
    }
    Ok(())
}

/// Arke: what the app wants of the GPU devices while no window is open, shared between the UI
/// thread (the platform) and any thread a window is asked for on (`prepare_gpu`).
struct GpuWanted {
    /// The app said it needs no GPU until it asks for a window ([`release_gpu_when_idle`]), and
    /// no window was asked for since.
    idle: bool,
    /// Why the user is away (`Presence::away`), or `None` while they are present. Written by the
    /// UI thread.
    away: Option<&'static str>,
    /// The platform let the devices go (`release_gpu_if_idle`); the next window makes them again.
    released: bool,
    /// Made again ahead while they were let go: when the user came back (`user_back`) or a
    /// window was asked for ([`prepare_gpu`]); taken by the next `attach_gpu`.
    ahead: Option<PendingDevices>,
    /// When a window was asked for while they were let go, for the log of the first frame after.
    asked_at: Option<Instant>,
    /// When the user came back and they started being made ahead, for the log.
    returned_at: Option<Instant>,
}

static GPU_WANTED: parking_lot::Mutex<GpuWanted> = parking_lot::Mutex::new(GpuWanted {
    idle: false,
    away: None,
    released: false,
    ahead: None,
    asked_at: None,
    returned_at: None,
});
/// The platform window (an `HWND`) and its validation number, for messages from outside the
/// platform: [`release_gpu_when_idle`] and the last renderer dropped. 0 while there is none.
static PLATFORM_WINDOW: AtomicIsize = AtomicIsize::new(0);
static PLATFORM_VALIDATION: AtomicUsize = AtomicUsize::new(0);

/// What `release_gpu_if_idle` is to do with the devices.
#[derive(Debug, PartialEq, Eq)]
enum LetGo {
    /// Let them go now: the user is away, for this reason.
    Now(&'static str),
    /// They are gone already.
    Already,
    /// The app needs them (it didn't say otherwise, or asked for a window since), or the user is
    /// present.
    Keep,
}

/// What `attach_gpu` found of devices let go.
#[derive(Default)]
struct Returning {
    /// They had been let go: these are made again.
    released: bool,
    ahead: Option<PendingDevices>,
    asked_at: Option<Instant>,
    returned_at: Option<Instant>,
}

impl GpuWanted {
    fn platform_window_made(handle: HWND, validation_number: usize) {
        PLATFORM_VALIDATION.store(validation_number, Ordering::Relaxed);
        PLATFORM_WINDOW.store(handle.0 as isize, Ordering::Release);
    }

    fn platform_window_gone(handle: HWND) {
        let _ = PLATFORM_WINDOW.compare_exchange(
            handle.0 as isize,
            0,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        Self::forget();
    }

    /// Asks the platform window to look whether the devices can go (`release_gpu_if_idle`).
    /// Posted, so it runs from the message loop, after what the UI thread is doing now. Any
    /// thread.
    fn post_release_check() {
        let window = PLATFORM_WINDOW.load(Ordering::Acquire);
        if window == 0 {
            return;
        }
        unsafe {
            PostMessageW(
                Some(HWND(window as *mut _)),
                WM_GPUI_RELEASE_GPU,
                WPARAM(PLATFORM_VALIDATION.load(Ordering::Relaxed)),
                LPARAM(0),
            )
        }
        .log_err();
    }

    /// A window opens: the devices stay.
    fn not_idle() {
        GPU_WANTED.lock().idle = false;
    }

    fn is_idle() -> bool {
        GPU_WANTED.lock().idle
    }

    /// Whether `release_gpu_if_idle` lets the devices go, marking them gone if so: only while the
    /// app needs none and the user is away. Devices made ahead for a user who is away again go as
    /// well.
    fn let_go() -> LetGo {
        let mut wanted = GPU_WANTED.lock();
        match (wanted.idle, wanted.away, wanted.released) {
            (true, Some(_), true) => {
                if wanted.ahead.take().is_some() {
                    log::info!("user away again: the GPU devices made ahead go too");
                }
                wanted.returned_at = None;
                wanted.asked_at = None;
                LetGo::Already
            }
            (true, Some(why), false) => {
                wanted.released = true;
                LetGo::Now(why)
            }
            (_, _, true) => LetGo::Already,
            (_, _, false) => LetGo::Keep,
        }
    }

    /// The user went away (`Some`, why) or is present (`None`). UI thread.
    fn set_away(why: Option<&'static str>) {
        GPU_WANTED.lock().away = why;
    }

    /// The user came back: if the devices were let go, they start being made again now, on a
    /// thread of their own, so the next window finds them ready. UI thread.
    fn user_back() {
        let mut wanted = GPU_WANTED.lock();
        wanted.away = None;
        if wanted.released && wanted.ahead.is_none() {
            log::info!("user back: making the GPU devices again ahead of a window");
            wanted.ahead = Some(PendingDevices::start());
            wanted.returned_at = Some(Instant::now());
        }
    }

    /// `attach_gpu` makes the devices for a window: what was started ahead, if they were let go.
    fn window_opens() -> Returning {
        let mut wanted = GPU_WANTED.lock();
        wanted.idle = false;
        if !std::mem::take(&mut wanted.released) {
            return Returning::default();
        }
        Returning {
            released: true,
            ahead: wanted.ahead.take(),
            asked_at: wanted.asked_at.take(),
            returned_at: wanted.returned_at.take(),
        }
    }

    /// Headless, or the platform is gone: nothing is to be made again, and devices made ahead
    /// for nothing are dropped as they arrive. Whether the user is away stays as it was.
    fn forget() {
        let mut wanted = GPU_WANTED.lock();
        wanted.idle = false;
        wanted.released = false;
        wanted.ahead = None;
        wanted.asked_at = None;
        wanted.returned_at = None;
    }
}

/// Arke: the app needs no GPU until it asks for a window again (the last window closed and its
/// background work is done). Once no window is left, the last one's renderer included, and while
/// the user is away (the session locked, the display off, the system going to sleep), the
/// platform lets the DirectX devices go, and with them everything made on them and what the
/// graphics driver keeps for them (its threads, timers and memory pools). While the user is
/// present they stay, and only the memory the closed windows left is given back. Windows can
/// still be opened: the next one makes the devices again, from those started when the user came
/// back or when [`prepare_gpu`] was called. Undone by [`prepare_gpu`] and by any window opening.
/// Any thread; does nothing without a windowed platform.
pub fn release_gpu_when_idle() {
    GPU_WANTED.lock().idle = true;
    GpuWanted::post_release_check();
}

thread_local! {
    /// Arke: the platform whose thread this is, for [`handle_message`].
    static HERE: RefCell<Weak<WindowsPlatformInner>> = const { RefCell::new(Weak::new()) };
}

/// Arke: handles `msg` as the app's own loop does, for a loop the app runs while it waits for
/// something: a key press goes to its window before any window procedure, which ignores it.
pub fn handle_message(msg: &MSG) {
    let platform = HERE.with(|here| here.borrow().upgrade());
    if !platform.is_some_and(|platform| platform.translate_accelerator(msg)) {
        // SAFETY: `msg` was taken from this thread's queue.
        unsafe {
            _ = TranslateMessage(msg);
            DispatchMessageW(msg);
        }
    }
}

type PresenceCallback = std::sync::Arc<dyn Fn(Option<&'static str>) + Send + Sync>;

static PRESENCE_CALLBACK: parking_lot::Mutex<Option<PresenceCallback>> =
    parking_lot::Mutex::new(None);

/// Arke: the app is told, by the one detector the GPU release follows (`Presence`), as the user
/// goes away (`Some`, why: the session locked, the display off, the system going to sleep) and as
/// they come back (`None`), so what else the app keeps for a user who is there can follow it. Runs
/// on the platform's thread, so it must not wait for anything: hand work to a thread of its own.
/// The platform watches this only once the app asked for the GPU to be let go
/// ([`release_gpu_when_idle`]); one callback, a later one replaces it. Any thread.
pub fn on_user_presence(callback: impl Fn(Option<&'static str>) + Send + Sync + 'static) {
    *PRESENCE_CALLBACK.lock() = Some(std::sync::Arc::new(callback));
}

fn tell_presence(away: Option<&'static str>) {
    let callback = PRESENCE_CALLBACK.lock().clone();
    if let Some(callback) = callback {
        callback(away);
    }
}

/// Arke: a window is about to be asked for. If the DirectX devices were let go
/// ([`release_gpu_when_idle`]) and nothing started them again since, they start being made now,
/// on a thread of their own, so the window waits only for what isn't ready by the time it is
/// made; otherwise this only keeps them. Any thread, as early as the request is known.
pub fn prepare_gpu() {
    let mut wanted = GPU_WANTED.lock();
    wanted.idle = false;
    if !wanted.released {
        return;
    }
    wanted.asked_at = Some(Instant::now());
    if wanted.ahead.is_none() {
        log::info!("a window is asked for: making the GPU devices again");
        wanted.ahead = Some(PendingDevices::start());
    }
}

/// Arke: the last window renderer was dropped (see `DirectXRenderer`'s `Drop`): the devices may
/// go now if the app needs none (`release_gpu_if_idle`). UI thread.
pub(crate) fn last_renderer_gone() {
    GpuWanted::post_release_check();
}

/// Arke: the first frame presented after the devices came back, logged with how long after a
/// window was asked for it came: what letting them go costs the first window.
struct FirstFrameAfterRelease;

/// When the devices were asked back, until the first frame after them is presented.
static FIRST_FRAME_SINCE: parking_lot::Mutex<Option<Instant>> = parking_lot::Mutex::new(None);
/// Whether [`FIRST_FRAME_SINCE`] waits for a frame: read on every present, so a load is all a
/// frame pays.
static FIRST_FRAME_ARMED: AtomicBool = AtomicBool::new(false);

impl FirstFrameAfterRelease {
    fn arm(since: Instant) {
        *FIRST_FRAME_SINCE.lock() = Some(since);
        FIRST_FRAME_ARMED.store(true, Ordering::Release);
    }
}

/// Arke: a frame was presented (`DirectXRenderer::present`). UI thread.
#[inline]
pub(crate) fn frame_presented() {
    if !FIRST_FRAME_ARMED.load(Ordering::Relaxed) {
        return;
    }
    FIRST_FRAME_ARMED.store(false, Ordering::Relaxed);
    if let Some(since) = FIRST_FRAME_SINCE.lock().take() {
        log::info!(
            "first frame after the GPU devices came back: {:.1} ms after a window was asked for",
            since.elapsed().as_secs_f64() * 1000.0
        );
    }
}

const PLATFORM_WINDOW_CLASS_NAME: PCWSTR = w!("Zed::PlatformWindow");

fn register_platform_window_class() {
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_procedure),
        lpszClassName: PCWSTR(PLATFORM_WINDOW_CLASS_NAME.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };
}

/// Arke: runs a foreground task with the UI thread marked busy with it, by where it was spawned
/// (see `ui_activity.rs`).
#[inline(always)]
fn run_marked(runnable: RunnableVariant) {
    let _busy = crate::ui_activity::task(runnable.metadata().location);
    WindowsDispatcher::execute_runnable(runnable);
}

unsafe extern "system" fn window_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Arke: the UI thread is busy with this message until it returns (see `ui_activity.rs`);
    // `run_foreground_task` marks each task it runs.
    let _busy = crate::ui_activity::message(msg);
    if msg == WM_NCCREATE {
        let params = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let creation_context = params.lpCreateParams as *mut PlatformWindowCreateContext;
        let creation_context = unsafe { &mut *creation_context };

        let Some(main_sender) = creation_context.main_sender.take() else {
            creation_context.inner = Some(Err(anyhow!("missing main sender")));
            return LRESULT(0);
        };
        let dispatcher = Arc::new(WindowsDispatcher::new(
            main_sender,
            hwnd,
            creation_context.validation_number,
        ));
        // Arke: for loops a task runs itself (see `run_tasks_in_nested_loop`).
        crate::dispatcher::set_main_dispatcher(&dispatcher);
        creation_context.dispatcher = Some(dispatcher);

        return match WindowsPlatformInner::new(creation_context) {
            Ok(inner) => {
                let weak = Box::new(Rc::downgrade(&inner));
                HERE.with(|here| *here.borrow_mut() = Rc::downgrade(&inner));
                unsafe { set_window_long(hwnd, GWLP_USERDATA, Box::into_raw(weak) as isize) };
                creation_context.inner = Some(Ok(inner));
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            Err(error) => {
                creation_context.inner = Some(Err(error));
                LRESULT(0)
            }
        };
    }

    let ptr = unsafe { get_window_long(hwnd, GWLP_USERDATA) } as *mut Weak<WindowsPlatformInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let inner = unsafe { &*ptr };
    let result = if let Some(inner) = inner.upgrade() {
        if cfg!(debug_assertions) {
            let inner = std::panic::AssertUnwindSafe(inner);
            match std::panic::catch_unwind(|| { inner }.handle_msg(hwnd, msg, wparam, lparam)) {
                Ok(result) => result,
                Err(_) => std::process::abort(),
            }
        } else {
            inner.handle_msg(hwnd, msg, wparam, lparam)
        }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    };

    if msg == WM_NCDESTROY {
        unsafe { set_window_long(hwnd, GWLP_USERDATA, 0) };
        unsafe { drop(Box::from_raw(ptr)) };
    }

    result
}

/// Copies the username and secret out of a credential returned by `CredReadW`.
///
/// Both `UserName` and `CredentialBlob` are optional in Credential Manager and
/// come back as null pointers when absent, so they are treated as empty here.
///
/// # Safety
///
/// A non-null `UserName` must point to a NUL-terminated wide string and a
/// non-null `CredentialBlob` must be readable for `CredentialBlobSize` bytes,
/// as is the case for credentials returned by `CredReadW`.
unsafe fn username_and_password(credential: &CREDENTIALW) -> Result<(String, Vec<u8>)> {
    let username = if credential.UserName.is_null() {
        String::new()
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { credential.UserName.to_string()? }
    };
    let password = if credential.CredentialBlob.is_null() {
        Vec::new()
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe {
            std::slice::from_raw_parts(
                credential.CredentialBlob,
                credential.CredentialBlobSize as usize,
            )
        }
        .to_vec()
    };
    Ok((username, password))
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use crate::clipboard::read_raw_clipboard_text;
    use crate::{read_from_clipboard, write_to_clipboard};
    use gpui::ClipboardItem;
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_SESSION, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
        CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::{encode_restart_arguments, username_and_password};

    /// Arke: whether the devices go with no window follows what the app last said
    /// (`release_gpu_when_idle`, a window opening) and whether the user is away; they come back
    /// ahead when the user does, and the next window finds them let go once.
    #[test]
    fn letting_the_gpu_go_follows_the_app() {
        use super::{GPU_WANTED, GpuWanted, LetGo, release_gpu_when_idle};

        const LOCKED: &str = "the session is locked";
        GpuWanted::forget();
        GpuWanted::set_away(None);
        assert_eq!(GpuWanted::let_go(), LetGo::Keep, "never asked");

        // Resident while the user is present: kept for the next window.
        // No platform window in a test: nothing is posted.
        release_gpu_when_idle();
        assert_eq!(GpuWanted::let_go(), LetGo::Keep, "the user is present");

        // A window opening undoes the request, also while away.
        GpuWanted::set_away(Some(LOCKED));
        GpuWanted::not_idle();
        assert_eq!(GpuWanted::let_go(), LetGo::Keep, "a window opened");

        // Resident while away (whichever came last): let go once.
        release_gpu_when_idle();
        assert_eq!(GpuWanted::let_go(), LetGo::Now(LOCKED));
        assert_eq!(GpuWanted::let_go(), LetGo::Already);

        // Back: made ahead at once, and gone again if the user leaves before a window opens.
        GpuWanted::user_back();
        assert!(GPU_WANTED.lock().ahead.is_some(), "made ahead as the user came back");
        assert_eq!(GpuWanted::let_go(), LetGo::Already, "present: the ones made ahead stay");
        assert!(GPU_WANTED.lock().ahead.is_some());
        GpuWanted::set_away(Some(LOCKED));
        assert_eq!(GpuWanted::let_go(), LetGo::Already);
        assert!(GPU_WANTED.lock().ahead.is_none(), "away again: they go too");

        // Back, and a window takes what was made ahead.
        GpuWanted::user_back();
        let back = GpuWanted::window_opens();
        assert!(back.released && back.ahead.is_some() && back.returned_at.is_some());
        assert!(back.asked_at.is_none(), "no window was asked for before");
        drop(back);
        assert!(!GpuWanted::window_opens().released, "only the first window makes them");
        assert_eq!(GpuWanted::let_go(), LetGo::Keep, "a window opened");

        // The last window closes while the user is away: let go.
        GpuWanted::set_away(Some("the display is off"));
        release_gpu_when_idle();
        assert_eq!(GpuWanted::let_go(), LetGo::Now("the display is off"));
        GpuWanted::forget();
        GpuWanted::set_away(None);
    }

    /// Arke: the user is away while any of the session's lock, the display being off or sleep
    /// holds.
    #[test]
    fn away_while_locked_dark_or_asleep() {
        use super::Presence;

        assert_eq!(Presence::default().away(), None);
        let locked = Presence {
            locked: true,
            ..Presence::default()
        };
        assert_eq!(locked.away(), Some("the session is locked"));
        let dark = Presence {
            display_off: true,
            ..Presence::default()
        };
        assert_eq!(dark.away(), Some("the display is off"));
        // Unlocked, the display still off: away.
        assert!(
            Presence {
                locked: false,
                ..dark
            }
            .away()
            .is_some()
        );
        let asleep = Presence {
            asleep: true,
            ..locked
        };
        assert_eq!(asleep.away(), Some("the system is going to sleep"));
    }

    #[test]
    fn test_read_credential_with_username() {
        assert_eq!(
            round_trip_credential(Some("alice"), b"secret"),
            ("alice".to_string(), b"secret".to_vec())
        );
    }

    #[test]
    fn test_read_credential_without_username() {
        assert_eq!(
            round_trip_credential(None, b"secret"),
            (String::new(), b"secret".to_vec())
        );
    }

    fn round_trip_credential(username: Option<&str>, secret: &[u8]) -> (String, Vec<u8>) {
        let mut target_name: Vec<u16> = format!(
            "zed-test-{}-{}",
            std::process::id(),
            username.unwrap_or_default()
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let mut username: Vec<u16> = username
            .map(|username| username.encode_utf16().chain(Some(0)).collect())
            .unwrap_or_default();
        let mut secret = secret.to_vec();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR::from_raw(target_name.as_mut_ptr()),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_mut_ptr(),
            Persist: CRED_PERSIST_SESSION,
            UserName: if username.is_empty() {
                PWSTR::null()
            } else {
                PWSTR::from_raw(username.as_mut_ptr())
            },
            ..CREDENTIALW::default()
        };
        let target_name = PCWSTR::from_raw(target_name.as_ptr());
        unsafe { CredWriteW(&credential, 0) }.unwrap();

        let mut credentials: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe { CredReadW(target_name, CRED_TYPE_GENERIC, None, &mut credentials) }.unwrap();
        let result = unsafe { username_and_password(&*credentials) };
        unsafe { CredFree(credentials as *const _ as _) };
        unsafe { CredDeleteW(target_name, CRED_TYPE_GENERIC, None) }.unwrap();
        result.unwrap()
    }

    #[test]
    fn test_encode_restart_arguments() {
        assert_eq!(encode_restart_arguments(&[]), OsStr::new(""));
        assert_eq!(
            encode_restart_arguments(&[
                OsString::from("--user-data-dir"),
                OsString::from(r"C:\Zed Data"),
            ]),
            OsStr::new(r#""--user-data-dir" "C:\Zed Data""#)
        );
        assert_eq!(
            encode_restart_arguments(&[OsString::from(r"C:\")]),
            OsStr::new(r#""C:\\""#)
        );
    }

    #[test]
    fn test_clipboard() {
        let item = ClipboardItem::new_string("你好，我是张小白".to_string());
        write_to_clipboard(item.clone());
        assert_eq!(read_from_clipboard(), Some(item));

        let item = ClipboardItem::new_string("12345".to_string());
        write_to_clipboard(item.clone());
        assert_eq!(read_from_clipboard(), Some(item));

        let item = ClipboardItem::new_string_with_json_metadata("abcdef".to_string(), vec![3, 4]);
        write_to_clipboard(item.clone());
        assert_eq!(read_from_clipboard(), Some(item));

        let item =
            ClipboardItem::new_string_with_json_metadata("before\0after".to_string(), vec![12]);
        write_to_clipboard(item);
        assert_eq!(
            read_from_clipboard(),
            Some(ClipboardItem::new_string_with_json_metadata(
                "before after".to_string(),
                vec![12],
            )),
        );

        let item = ClipboardItem::new_string_with_json_metadata("a\nb\nc".to_string(), vec![5]);
        write_to_clipboard(item.clone());
        assert_eq!(read_raw_clipboard_text().as_deref(), Some("a\r\nb\r\nc"));
        assert_eq!(read_from_clipboard(), Some(item));

        let item =
            ClipboardItem::new_string_with_json_metadata("a\r\nb\nc\rd".to_string(), vec![6]);
        write_to_clipboard(item);
        assert_eq!(read_raw_clipboard_text().as_deref(), Some("a\r\nb\r\nc\rd"));
        assert_eq!(
            read_from_clipboard(),
            Some(ClipboardItem::new_string_with_json_metadata(
                "a\nb\nc\rd".to_string(),
                vec![6],
            )),
        );
    }
}
